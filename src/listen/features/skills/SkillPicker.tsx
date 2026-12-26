// Skill picker popover for the history detail view. It lists the skills the
// user actually installed for a client, copies the matching invocation for the
// open recording, and points at the Skills plaza for anything else. Installing
// and updating stays in the plaza; this only hands a command to the agent.

import { Check, ChevronDown, Copy } from "lucide-react";
import { lazy, Suspense, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import { KiwordButton } from "../../ui/components/KiwordButton";
import { cn } from "../../ui/utils/cn";
import { useSkillCatalog, warmSkillCatalog } from "./skillCatalogStore";
import type { McpStatusSnapshot } from "@/bindings";

const McpSetup = lazy(async () => ({
  default: (await import("../mcp-settings/McpSettingsModule")).McpSettingsModule,
}));

type Target = "codex" | "claude-code" | "workbuddy";
// Maps a picker target to the matching MCP status snapshot key.
const mcpClient = (
  client: Target | undefined,
): "codex" | "claudeCode" | "workbuddy" =>
  client === "codex"
    ? "codex"
    : client === "workbuddy"
      ? "workbuddy"
      : "claudeCode";
type Row = {
  id: string;
  name: string;
  description: string;
  category: string;
  group: string;
  mcp?: string[];
};

export function SkillPicker({
  recording,
  onOpenSkills,
}: {
  recording: { id: number; mode: string; title: string };
  onOpenSkills: () => void;
}) {
  const { t } = useTranslation();
  const label = (key: string) => t("listen.skills." + key);
  const { snapshot: data } = useSkillCatalog();
  const [open, setOpen] = useState(false);
  const [target, setTarget] = useState<Target>();
  const [copied, setCopied] = useState("");
  const [error, setError] = useState("");
  const [setup, setSetup] = useState<{ prompt: string; name: string }>();
  const [status, setStatus] = useState<McpStatusSnapshot | null>();
  const root = useRef<HTMLDivElement>(null);

  useEffect(() => {
    void warmSkillCatalog();
  }, []);
  // Popovers close on the two things users expect: a click outside and Escape.
  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: MouseEvent) => {
      if (root.current && !root.current.contains(event.target as Node))
        setOpen(false);
    };
    const onEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onEscape);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onEscape);
    };
  }, [open]);

  // Only skills installed for a client are offered, so a copied command is one
  // the agent can resolve. Local skills sit alongside catalog ones.
  const candidates: Row[] = [
    ...(data?.cache?.catalog.skills ?? []),
    ...(data?.customSkills ?? []).map((s) => ({
      id: s.id,
      name: `/${s.id}`,
      description: s.description,
      category: "other",
      group: "after",
    })),
  ];
  const installedFor = (client: Target) =>
    candidates.filter((s) =>
      client === "codex"
        ? !!data?.intact.includes(s.id) ||
          !!data?.registrations?.[s.id]?.codexIntact
        : client === "workbuddy"
          ? !!data?.registrations?.[s.id]?.workbuddyIntact
          : !!data?.registrations?.[s.id]?.claudeCodeIntact,
    );
  // A target only appears when it has at least one skill, so the picker never
  // offers a client the user would have nothing to run in.
  const targets = (["codex", "claude-code", "workbuddy"] as const).filter(
    (client) => installedFor(client).length > 0,
  );
  const active = target && targets.includes(target) ? target : targets[0];
  const recommended = (s: Row) =>
    recording.mode === "lecture"
      ? s.category === "learning"
      : s.category === "meeting" && s.group === "after";
  // The scene-matching skill floats to the top: it is the one the user most
  // likely opened the picker for.
  const rows = active
    ? [...installedFor(active)].sort(
        (a, b) => Number(recommended(b)) - Number(recommended(a)),
      )
    : [];
  const agent = active === "codex" && !!data?.clients.codex_desktop;
  const needsMcp = open && rows.some(s => s.mcp?.length);
  useEffect(() => {
    let current = true;
    setStatus(undefined);
    if (needsMcp) {
      void invoke<McpStatusSnapshot>("get_mcp_status").then(
        value => { if (current) setStatus(value); },
        () => { if (current) setStatus(null); },
      );
    }
    return () => { current = false; };
  }, [needsMcp]);

  function reset() {
    setSetup(undefined);
    setCopied("");
    setError("");
  }

  async function pick(skill: Row) {
    // Each agent has its own invocation: Codex reads $name, Claude Code /name.
    const command = active === "codex" ? `$${skill.id}` : `/${skill.id}`;
    const prompt = t("listen.skills.prompt", {
      skill: command,
      id: recording.id,
    });
    setError("");
    if (skill.mcp?.length && status?.[mcpClient(active)] !== "installed") {
      setSetup({ prompt, name: skill.name });
      return;
    }
    try {
      await navigator.clipboard.writeText(prompt);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return;
    }
    setCopied(skill.id);
    if (agent) {
      setOpen(false);
      await invoke("open_listen_skill_agent", { agent: "codex" }).catch(
        () => {},
      );
    }
  }

  return (
    <div ref={root} className="relative">
      <KiwordButton
        variant="outline"
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => {
          setOpen(!open);
          reset();
        }}
      >
        {label("use")}
        <ChevronDown className="ms-1 h-4 w-4" aria-hidden="true" />
      </KiwordButton>
      {open && (
        <div
          role="dialog"
          aria-label={label("use")}
          className="absolute right-0 top-full z-30 mt-2 flex max-h-[min(70vh,30rem)] w-80 flex-col rounded-kw-xl border border-kw-border bg-kw-bg-card p-2 shadow-kw-lg"
        >
          <div className="shrink-0 px-2 pb-2">
            <p className="text-sm font-semibold text-kw-text-primary">
              {label("use")}
            </p>
            <p className="truncate text-xs text-kw-text-secondary">
              {recording.title}
            </p>
          </div>
          {/* The segmented control only appears when both clients have skills;
              with one it would be a switch with nothing to switch to. */}
          {targets.length > 1 && (
            <div className="mb-2 flex shrink-0 gap-1 rounded-kw-lg bg-kw-bg-hover p-1">
              {targets.map((client) => (
                <button
                  key={client}
                  type="button"
                  aria-pressed={client === active}
                  onClick={() => {
                    setTarget(client);
                    reset();
                  }}
                  className={cn(
                    "flex-1 rounded-kw-md px-2 py-1 text-xs font-medium transition-colors",
                    client === active
                      ? "bg-kw-bg-card text-kw-text-primary shadow-kw-sm"
                      : "text-kw-text-secondary hover:text-kw-text-primary",
                  )}
                >
                  {label(
                    client === "codex"
                      ? "clientCodex"
                      : client === "workbuddy"
                        ? "clientWorkbuddy"
                        : "clientClaudeCode",
                  )}
                </button>
              ))}
            </div>
          )}
          {setup ? (
            <>
              <p className="px-2 text-sm font-medium">{setup.name}</p>
              <Suspense fallback={<p role="status">{t("listen.mcp.state.checking")}</p>}>
                <McpSetup initialClient={mcpClient(active)} invocation={setup.prompt} />
              </Suspense>
            </>
          ) : rows.length === 0 ? (
            <p className="shrink-0 px-2 py-3 text-xs text-kw-text-secondary">
              {label("pickerEmpty")}
            </p>
          ) : (
            <ul className="min-h-0 flex-1 overflow-y-auto overscroll-contain">
              {rows.map((skill) => (
                <li key={skill.id}>
                  <button
                    type="button"
                    disabled={!!skill.mcp?.length && status === undefined}
                    onClick={() => void pick(skill)}
                    className="flex w-full items-center gap-2 rounded-kw-lg px-2 py-2 text-left transition-colors hover:bg-kw-bg-hover"
                  >
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-sm font-medium text-kw-text-primary">
                        {skill.name}
                      </span>
                      <span className="mt-0.5 block truncate text-xs text-kw-text-secondary">
                        {skill.description}
                      </span>
                    </span>
                    {copied === skill.id ? (
                      <Check
                        className="h-4 w-4 shrink-0 text-kw-primary-600 dark:text-kw-primary-400"
                        aria-hidden="true"
                      />
                    ) : (
                      <Copy
                        className="h-4 w-4 shrink-0 text-kw-text-secondary"
                        aria-hidden="true"
                      />
                    )}
                  </button>
                </li>
              ))}
            </ul>
          )}
          {(copied || error) && (
            <p
              role={error ? "alert" : "status"}
              className={cn(
                "shrink-0 px-2 pt-1 text-xs",
                error ? "text-kw-error" : "text-kw-text-secondary",
              )}
            >
              {error || label("promptCopied")}
            </p>
          )}
          <div className="mt-1 shrink-0 border-t border-kw-border pt-1">
            <button
              type="button"
              onClick={onOpenSkills}
              className="w-full rounded-kw-lg px-2 py-2 text-left text-sm text-kw-primary-600 transition-colors hover:bg-kw-bg-hover dark:text-kw-primary-400"
            >
              {label("others")}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
