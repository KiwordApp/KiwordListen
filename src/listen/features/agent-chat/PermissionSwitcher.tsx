// Composer permission picker (modeled on Orca's chat permission modes).
//
// Lists the modes the current agent supports: Ask for approval, Accept edits,
// Approve for me, and Full access. The selected mode is staged for the next
// message in this conversation and remembered locally.

import { useState, type ElementType } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import {
  ChevronDown,
  FilePenLine,
  Hand,
  ShieldAlert,
  ShieldCheck,
} from "lucide-react";
import type { AgentPermissionMode } from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import {
  KiwordDropdownMenu,
  type KiwordDropdownMenuItem,
} from "@listen/ui/components/KiwordDropdownMenu";
import { cn } from "@listen/ui/utils/cn";

const MODE_ICONS: Record<AgentPermissionMode, ElementType> = {
  ask: Hand,
  "accept-edits": FilePenLine,
  auto: ShieldCheck,
  "full-access": ShieldAlert,
};

const MODE_LABEL_KEYS: Record<AgentPermissionMode, string> = {
  ask: "listen.agentChat.permission.ask",
  "accept-edits": "listen.agentChat.permission.acceptEdits",
  auto: "listen.agentChat.permission.auto",
  "full-access": "listen.agentChat.permission.fullAccess",
};

const MODE_DESC_KEYS: Record<AgentPermissionMode, string> = {
  ask: "listen.agentChat.permission.askDesc",
  "accept-edits": "listen.agentChat.permission.acceptEditsDesc",
  auto: "listen.agentChat.permission.autoDesc",
  "full-access": "listen.agentChat.permission.fullAccessDesc",
};

function modeLabel(t: TFunction, mode: AgentPermissionMode): string {
  return t(MODE_LABEL_KEYS[mode]);
}

interface PermissionSwitcherProps {
  /** The current agent's supported modes, in catalog order. */
  modes: AgentPermissionMode[];
  value: AgentPermissionMode;
  onChange: (mode: AgentPermissionMode) => void;
}

export function PermissionSwitcher({
  modes,
  value,
  onChange,
}: PermissionSwitcherProps) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const CurrentIcon = MODE_ICONS[value];
  const fullAccess = value === "full-access";
  const currentLabel = modeLabel(t, value);
  const currentTitle = `${currentLabel} · ${t(MODE_DESC_KEYS[value])}`;
  const items: KiwordDropdownMenuItem[] = modes.map((mode) => ({
    id: mode,
    icon: MODE_ICONS[mode],
    label: modeLabel(t, mode),
    description: t(MODE_DESC_KEYS[mode]),
    checked: mode === value,
    onClick: () => onChange(mode),
  }));

  return (
    <div className="relative shrink-0">
      <KiwordButton
        type="button"
        variant="ghost"
        size="sm"
        onClick={() => setOpen((prev) => !prev)}
        onMouseDown={(event) => event.stopPropagation()}
        aria-label={`${t("listen.agentChat.permission.label")}: ${currentLabel}`}
        aria-haspopup="menu"
        aria-expanded={open}
        title={currentTitle}
        className="gap-1.5 px-2 text-kw-text-secondary hover:bg-kw-bg-hover hover:text-kw-text-primary"
      >
        <CurrentIcon
          className={cn("h-4 w-4 shrink-0", fullAccess && "text-kw-warning")}
          aria-hidden="true"
        />
        <span
          className={cn(
            "hidden max-w-[10rem] truncate text-sm font-medium @xl:block",
            fullAccess ? "text-kw-warning" : "text-kw-text-primary",
          )}
        >
          {currentLabel}
        </span>
        <ChevronDown
          className="hidden h-3.5 w-3.5 shrink-0 @xl:block"
          aria-hidden="true"
        />
      </KiwordButton>
      <KiwordDropdownMenu
        isOpen={open}
        onClose={() => setOpen(false)}
        align="top"
        groups={[{ items }]}
      />
    </div>
  );
}
