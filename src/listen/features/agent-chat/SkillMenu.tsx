// Composer skills menu: lists the skills installed for the current agent and
// inserts the agent's invocation into the draft when one is picked.

import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Sparkles } from "lucide-react";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordDropdownMenu } from "@listen/ui/components/KiwordDropdownMenu";
import { invokeSkill, type AgentSkill } from "./agentSkills";

interface SkillMenuProps {
  agentId: string;
  agentName: string;
  skills: AgentSkill[];
  onPick: (skill: AgentSkill) => void;
  onOpenSkills?: () => void;
}

export function SkillMenu({
  agentId,
  agentName,
  skills,
  onPick,
  onOpenSkills,
}: SkillMenuProps) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const label = t("listen.agentChat.skills.label");

  return (
    <div className="relative shrink-0">
      <KiwordButton
        type="button"
        variant="ghost"
        size="icon"
        onClick={() => setOpen((prev) => !prev)}
        onMouseDown={(event) => event.stopPropagation()}
        aria-label={label}
        aria-haspopup="menu"
        aria-expanded={open}
        title={label}
        className="h-8 w-8 shrink-0 text-kw-text-secondary hover:bg-kw-bg-hover hover:text-kw-text-primary"
      >
        <Sparkles className="h-4 w-4 shrink-0" aria-hidden="true" />
      </KiwordButton>
      <KiwordDropdownMenu
        isOpen={open}
        onClose={() => setOpen(false)}
        align="top"
        className="w-72"
      >
        {skills.length === 0 ? (
          <div className="flex flex-col items-start gap-2 px-3 py-2">
            <p className="text-xs text-kw-text-secondary">
              {t("listen.agentChat.skills.noSkills", { agent: agentName })}
            </p>
            {onOpenSkills && (
              <KiwordButton
                type="button"
                variant="outline"
                size="sm"
                onClick={() => {
                  setOpen(false);
                  onOpenSkills();
                }}
              >
                {t("listen.agentChat.skills.openSkills")}
              </KiwordButton>
            )}
          </div>
        ) : (
          <div className="flex max-h-72 flex-col gap-0.5 overflow-y-auto">
            {skills.map((skill) => {
              const invocation = invokeSkill(agentId, skill.id);
              return (
                <button
                  key={skill.id}
                  type="button"
                  onClick={() => {
                    setOpen(false);
                    onPick(skill);
                  }}
                  className="flex w-full flex-col items-start gap-0.5 rounded-kw-lg px-3 py-2 text-left transition-colors hover:bg-kw-bg-hover"
                >
                  <span className="flex w-full items-center justify-between gap-2">
                    <span className="truncate text-sm font-medium text-kw-text-primary">
                      {skill.name}
                    </span>
                    {skill.name !== invocation && (
                      <code className="shrink-0 font-mono text-[11px] text-kw-text-muted">
                        {invocation}
                      </code>
                    )}
                  </span>
                  {skill.description && (
                    <span className="w-full truncate text-xs text-kw-text-secondary">
                      {skill.description}
                    </span>
                  )}
                </button>
              );
            })}
          </div>
        )}
      </KiwordDropdownMenu>
    </div>
  );
}
