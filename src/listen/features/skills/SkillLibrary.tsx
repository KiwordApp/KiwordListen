import {
  ArrowLeft,
  Check,
  ChevronDown,
  ChevronRight,
  Plus,
  RefreshCw,
  Search,
} from "lucide-react";
import "./skills.css";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

import { useTranslation } from "react-i18next";
import { AppWindowControls } from "../../ui/components/AppWindowChrome";
import { KiwordButton } from "../../ui/components/KiwordButton";
import { Modal } from "../../ui/components/Modal";
import { cn } from "../../ui/utils/cn";
import { McpSettingsModule } from "../mcp-settings/McpSettingsModule";

import type { McpStatusSnapshot, Skill, SkillRecord } from "@/bindings";
import { mcpLabel } from "./mcpStatus";
import { OfficialPrompt, readOfficialBody } from "./SkillPrompts";
type Agent = "codex" | "claude" | "claude-code" | "workbuddy";
import {
  readSkillSnapshot as load,
  refreshSkills,
  useSkillCatalog,
  warmSkillCatalog,
} from "./skillCatalogStore";
type UpdateReport = {
  updated: string[];
  failed: { id: string; message: string }[];
};
type ResetReport = { backups: string[] };
// Trail mark for filter options whose group contains an available update.
const UPDATE_MARKER = " ●";

export function SkillLibrary({
  onImmersiveChange,
}: {
  /** Reports whether a skill's detail, edit or MCP view is open, so the shell
   *  can hide its navigation for a focused, full-width view. */
  onImmersiveChange?: (immersive: boolean) => void;
}) {
  const { t } = useTranslation();
  const label = (key: string) => t("listen.skills." + key);
  const { snapshot: data, refreshing, problem } = useSkillCatalog();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState("");
  const [mine, setMine] = useState(false);
  const [query, setQuery] = useState("");
  const [category, setCategory] = useState("");
  const [selected, setSelected] = useState("");
  const [preview, setPreview] = useState("");
  const [target, setTarget] = useState<Agent>();
  const [removing, setRemoving] = useState(false);
  const [resetting, setResetting] = useState(false);
  const [restoring, setRestoring] = useState(false);
  const [resetReport, setResetReport] = useState<ResetReport>();
  const [updateReport, setUpdateReport] = useState<UpdateReport>();
  const viewRevision = useRef(0);
  const [mcp, setMcp] = useState<McpStatusSnapshot | null>();
  const [probeRevision, setProbeRevision] = useState(0);
  const probe = useRef<{
    revision: number;
    result: Promise<McpStatusSnapshot | null>;
  }>();
  const [settings, setSettings] = useState(false);
  const [filter, setFilter] = useState("");
  const [editing, setEditing] = useState(false);
  const [customId, setCustomId] = useState("");
  const [customDescription, setCustomDescription] = useState("");
  const [customCategory, setCustomCategory] = useState("other");
  const [customBody, setCustomBody] = useState("");

  // The detail, edit and MCP views are second-level: report them so the shell
  // hides its navigation and the management view gets the full width.
  useLayoutEffect(() => {
    onImmersiveChange?.(selected !== "" || editing || settings);
  }, [selected, editing, settings, onImmersiveChange]);

  async function run(key: string, fn: () => Promise<unknown>) {
    setBusy(key);
    setError("");
    try {
      await fn();
      if (fn !== load) await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy("");
    }
  }
  useEffect(() => {
    void warmSkillCatalog();
  }, []);
  const listed = data?.cache?.catalog.skills ?? [];
  // A category is marked in the filter when any of its skills has an update.
  const categoryHasUpdate = (category: string) =>
    (data?.updates ?? []).some(
      (id) => listed.find((s) => s.id === id)?.category === category,
    );
  const customSkills =
    (
      data as typeof data & {
        customSkills?: Array<{
          id: string;
          description: string;
          body: string;
          category?: string;
        }>;
      }
    )?.customSkills ?? [];
  // Ids the user replaced with their own version. Such a copy takes precedence
  // over the official one, so every other source must skip these ids to avoid
  // listing the same Skill twice.
  const customIds = new Set(customSkills.map((s) => s.id));
  const inCatalog = (id: string) => listed.some((s) => s.id === id);
  const customEntries: Skill[] = customSkills.map((s) => ({
    id: s.id,
    name: `/${s.id}`,
    description: s.description,
    version: "local",
    category: s.category || "other",
    group: "after",
    agents: ["codex", "claude-code", "workbuddy"],
    mcp: [],
    url: "",
    sha256: "",
  }));
  const entries = Object.values({
    ...data?.records.claude_exports,
    ...data?.records.codex,
  });
  const source = mine
    ? [
        ...customEntries,
        ...entries
          .filter((e): e is SkillRecord => !!e)
          .filter((e) => !customIds.has(e.skill.id))
          .map((e) => listed.find((s) => s.id === e.skill.id) ?? e.skill),
        ...listed.filter(
          (s) =>
            !!data?.registrations?.[s.id]?.claudeCode &&
            !customIds.has(s.id) &&
            !entries.some((e) => e?.skill.id === s.id),
        ),
      ]
    : listed;
  const current = source.find((s) => s.id === selected);
  const available = (a: Agent) =>
    a === "codex"
      ? data?.clients.codex_cli || data?.clients.codex_desktop
      : a === "claude-code" || a === "workbuddy"
        ? true
        : data?.clients.claude_desktop;
  const agents =
    current?.agents.filter(
      (a): a is Agent =>
        (a === "codex" ||
          a === "claude" ||
          a === "claude-code" ||
          a === "workbuddy") &&
        !!available(a),
    ) ?? [];
  const agent = target && agents.includes(target) ? target : agents[0];
  // Installation state is tracked per client: Codex and Claude Code each hold
  // an intact managed copy, while Claude Desktop is served by an exported ZIP.
  const clientInstalled = (id: string, client: string) =>
    client === "codex"
      ? !!data?.intact.includes(id) || !!data?.registrations?.[id]?.codexIntact
      : client === "claude-code"
        ? !!data?.registrations?.[id]?.claudeCodeIntact
        : client === "workbuddy"
          ? !!data?.registrations?.[id]?.workbuddyIntact
          : client === "claude"
            ? !!data?.records.claude_exports[id]
            : false;
  const installedFor = (id: string, clients: string[]) =>
    clients.some((c) => clientInstalled(id, c));
  // Preview card: a lightweight popover with a one-click install/update that
  // targets the first available client, plus a link into the full detail view.
  const previewSkill = preview
    ? source.find((s) => s.id === preview)
    : undefined;
  // An official entry whose id already has a user-owned copy is shadowed by it.
  const previewForked =
    !mine && !!preview && customIds.has(preview) && inCatalog(preview);
  const previewAgents = (previewSkill?.agents ?? []).filter(
    (a): a is Agent =>
      (a === "codex" ||
        a === "claude" ||
        a === "claude-code" ||
        a === "workbuddy") &&
      !!available(a),
  );
  const previewAgent =
    target && previewAgents.includes(target)
      ? target
      : (previewAgents.find((a) => a === "codex") ?? previewAgents[0]);
  const clientName = (a: Agent) =>
    a === "claude"
      ? label("clientClaudeDesktop")
      : label(
          a === "codex"
            ? "clientCodex"
            : a === "workbuddy"
              ? "clientWorkbuddy"
              : "clientClaudeCode",
        );
  const previewAgentInstalled =
    !!preview && !!previewAgent && clientInstalled(preview, previewAgent);
  const previewReg = data?.registrations?.[preview];
  const previewUpdate =
    previewAgent === "codex"
      ? previewReg?.codexUpdate
      : previewAgent === "workbuddy"
        ? previewReg?.workbuddyUpdate
        : previewReg?.claudeCodeUpdate;
  const previewReset =
    previewAgent === "codex"
      ? previewReg?.codexResettable
      : previewAgent === "workbuddy"
        ? previewReg?.workbuddyResettable
        : previewReg?.claudeCodeResettable;
  const needsProbe = !!agent && !!current?.mcp.length && !settings;
  const mcpClient =
    agent === "claude"
      ? "claudeDesktop"
      : agent === "claude-code"
        ? "claudeCode"
        : agent === "workbuddy"
          ? "workbuddy"
          : "codex";
  useEffect(() => {
    if (!needsProbe || mcp !== undefined) return;
    if (probe.current?.revision !== probeRevision) {
      // An explicit recheck waits for any earlier request to finish.
      const result = Promise.resolve(probe.current?.result)
        .then(() => invoke<McpStatusSnapshot>("get_mcp_status"))
        .catch(() => null);
      probe.current = { revision: probeRevision, result };
    }
    let active = true;
    void probe.current.result.then((value) => {
      if (active) setMcp(value);
    });
    return () => {
      active = false;
    };
  }, [needsProbe, mcp, probeRevision]);
  function recheckMcp() {
    setMcp(undefined);
    setProbeRevision((revision) => revision + 1);
  }
  const custom = customSkills.find((s) => s.id === selected);
  const installed = custom
    ? !!data?.registrations?.[selected]?.codexIntact
    : data?.intact.includes(selected);
  const exported = data?.records.claude_exports[selected];
  const reg = data?.registrations?.[selected] as
    | {
        codex: boolean;
        codexIntact: boolean;
        codexLinked?: boolean;
        claudeExport: boolean;
        claudeCode: boolean;
        claudeCodeIntact: boolean;
        claudeCodeLinked?: boolean;
        workbuddy: boolean;
        workbuddyIntact: boolean;
        workbuddyLinked?: boolean;
        codexUpdate?: boolean;
        claudeCodeUpdate?: boolean;
        workbuddyUpdate?: boolean;
        codexResettable?: boolean;
        claudeCodeResettable?: boolean;
        workbuddyResettable?: boolean;
      }
    | undefined;
  const ccRegistered = !!reg?.claudeCode;
  const ccInstalled = !!reg?.claudeCodeIntact;
  const wbRegistered = !!reg?.workbuddy;
  const wbInstalled = !!reg?.workbuddyIntact;
  const catalogued = !!custom || listed.some((s) => s.id === selected);
  const viewingCustom = mine && !!custom;
  // A user-owned copy whose id also exists in the official catalog: the official
  // entry is shadowed, so installing it again would create a duplicate.
  const forked = !!custom && inCatalog(selected);
  const officialBlocked = forked && !viewingCustom;
  const canReset =
    catalogued &&
    !custom &&
    ((agent === "codex" && reg?.codexResettable) ||
      (agent === "claude-code" && reg?.claudeCodeResettable) ||
      (agent === "workbuddy" && reg?.workbuddyResettable));
  // Leaves the current second-level view (MCP settings, editor or detail) and
  // returns to the list. The back control lives in the page heading so every
  // second-level view shares one exit point.
  function goBack() {
    if (settings) {
      setSettings(false);
      recheckMcp();
      void load().catch((e) => setError(String(e)));
    } else if (editing) {
      setEditing(false);
    } else {
      select("");
    }
  }
  function select(id: string, chosenTarget?: Agent) {
    viewRevision.current++;
    setResetting(false);
    setRestoring(false);
    setResetReport(undefined);
    setUpdateReport(undefined);
    setSelected(id);
    setTarget(chosenTarget);
    setRemoving(false);
    setError("");
  }
  function action(op: string) {
    return run(op, () =>
      invoke("manage_listen_skill", { id: selected, action: op }),
    );
  }
  // Quick install/update from the preview card targets the user's preferred
  // available client without opening the full detail view.
  function previewAction(op: string) {
    return run(op, () =>
      invoke("manage_listen_skill", { id: preview, action: op }),
    );
  }
  // Turns an official Skill into the user's own version: the official body is
  // prefilled into the editor, and saving keeps the same id (a fork in place).
  function forkSkill() {
    return run("fork", async () => {
      if (!current) return;
      const body = await readOfficialBody(current);
      setCustomId(current.id);
      setCustomDescription(current.description);
      setCustomCategory(current.category || "other");
      setCustomBody(body);
      setEditing(true);
    });
  }
  // Lifecycle labels read naturally per scene: an interview shows "After the
  // interview" and study shows "Review" instead of the meeting wording. A
  // missing override falls back to the shared, scene-neutral label.
  const groupHeading = (key: string) => {
    const [scene, stage] = key.split("/");
    const phase = t(`listen.skills.group.${scene}.${stage}`, {
      defaultValue: t("listen.skills." + stage, { defaultValue: stage }),
    });
    return category
      ? phase
      : `${t("listen.skills." + scene, { defaultValue: scene })} · ${phase}`;
  };
  // Both views group by scene and stage so "My Skills" reads like the catalog.
  const groupKey = (s: Skill) => s.category + "/" + s.group;
  // Groups follow the catalog's category order and then a fixed stage order, so
  // one category stays together and the stages read in lifecycle order. The
  // "across" stage recalls earlier sessions prepared before the meeting, so it
  // comes first. Unknown categories and stages sort last.
  const stages = ["across", "before", "during", "after"];
  const categories = data?.cache?.catalog.categories ?? [];
  const groupRank = (key: string) => {
    const [scene, stage] = key.split("/");
    const c = categories.indexOf(scene);
    const s = stages.indexOf(stage);
    return (c < 0 ? categories.length : c) * 10 + (s < 0 ? stages.length : s);
  };
  const filtered = source.filter(
    (s) =>
      (!category || category === s.category) &&
      (!filter ||
        (filter === "installed"
          ? installedFor(s.id, s.agents)
          : filter === "custom"
            ? customIds.has(s.id)
            : filter === "update"
              ? data?.updates.includes(s.id)
              : !!data?.records.claude_exports[s.id])) &&
      (s.name + " " + s.description + " " + s.id)
        .toLowerCase()
        .includes(query.toLowerCase()),
  );
  const btn = (
    key: string,
    fn: () => void,
    disabled = false,
    variant: "ghost" | "outline" = "ghost",
  ) => (
    <KiwordButton
      variant={variant}
      // The back control mirrors the History/People detail back (a compact
      // ghost button) so second-level views read the same across modules.
      size={key === "back" ? "sm" : "default"}
      className={cn(
        key !== "back" && "text-kw-text-primary hover:bg-kw-bg-hover",
        // Outline buttons ship transparent; fill them so detail actions read
        // as buttons instead of blending into the page background.
        variant === "outline" && "bg-kw-bg-card",
      )}
      aria-pressed={
        key === "browse" ? !mine : key === "mine" ? mine : undefined
      }
      disabled={disabled}
      onClick={fn}
    >
      {key === "back" && <ArrowLeft className="h-4 w-4" aria-hidden="true" />}
      {key === "refresh" && <RefreshCw size={15} aria-hidden="true" />}
      {label(key)}
    </KiwordButton>
  );
  return (
    <section className="skill-module flex h-full min-h-0 flex-col">
      <header
        data-tauri-drag-region="deep"
        className="flex h-14 shrink-0 items-center gap-3 border-b border-kw-border bg-kw-bg-card pl-6"
      >
        {(current || editing || settings) && btn("back", goBack)}
        <h2 className="font-kw-display text-lg font-semibold text-kw-text-primary">
          {label("title")}
        </h2>
        {!current && !settings && (
          <div className="skill-sync ml-auto">
            {data?.cache && (
              <time
                title={new Date(data.cache.checked * 1000).toLocaleString()}
              >
                {new Date(data.cache.checked * 1000).toLocaleDateString()}
              </time>
            )}
            {btn(
              "refresh",
              () => {
                setUpdateReport(undefined);
                void refreshSkills();
              },
              !!busy || refreshing,
            )}
            {(data?.updates.length ?? 0) > 0 &&
              btn(
                "updateAll",
                () => {
                  setUpdateReport(undefined);
                  const revision = viewRevision.current;
                  void run("update-all", async () => {
                    const report = await invoke<UpdateReport>(
                      "update_listen_skills",
                    );
                    if (revision === viewRevision.current)
                      setUpdateReport(report);
                  });
                },
                !!busy || refreshing,
              )}
          </div>
        )}
        <AppWindowControls
          className={!current && !settings ? undefined : "ms-auto"}
        />
      </header>
      <div className="skill-workspace">
        {error && (
          <p
            role="alert"
            className="mb-3.5 rounded-kw-md border border-kw-error/40 bg-kw-error/10 px-3.5 py-2.5 text-sm text-kw-error"
          >
            {error}
          </p>
        )}
        {problem && !current && (
          <p role="status">
            {label(
              problem === "noRelease"
                ? data?.cache
                  ? "noReleaseCached"
                  : "noRelease"
                : data?.cache
                  ? "offlineCached"
                  : "offline",
            )}
          </p>
        )}
        {settings ? (
          <>
            <McpSettingsModule
              initialClient={mcpClient}
              invocation={
                agent && agent !== "claude" && clientInstalled(selected, agent)
                  ? `${agent === "codex" ? "$" : "/"}${selected}`
                  : undefined
              }
            />
          </>
        ) : editing ? (
          <div className="skill-detail space-y-4">
            <label>
              {label("customName")}
              <input
                className="w-full"
                value={customId}
                disabled={!!custom}
                onChange={(e) => setCustomId(e.target.value)}
              />
            </label>
            <label>
              {label("customDescription")}
              <input
                className="w-full"
                value={customDescription}
                onChange={(e) => setCustomDescription(e.target.value)}
              />
            </label>
            <label>
              {label("customCategory")}
              <select
                className="w-full"
                value={customCategory}
                onChange={(e) => setCustomCategory(e.target.value)}
              >
                {[
                  ...new Set([
                    ...(data?.cache?.catalog.categories ?? []),
                    "other",
                  ]),
                ].map((c) => (
                  <option key={c} value={c}>
                    {t("listen.skills." + c, { defaultValue: c })}
                  </option>
                ))}
              </select>
            </label>
            <label>
              {label("customContent")}
              <textarea
                className="w-full"
                rows={12}
                value={customBody}
                onChange={(e) => setCustomBody(e.target.value)}
              />
            </label>
            {btn(
              "saveCustom",
              () =>
                void run("save-custom", async () => {
                  await invoke("save_listen_custom_skill", {
                    skill: {
                      id: customId,
                      description: customDescription,
                      category: customCategory,
                      body: customBody,
                    },
                  });
                  setEditing(false);
                  setMine(true);
                  setSelected(customId);
                }),
              !!busy,
              "outline",
            )}
          </div>
        ) : current ? (
          <div className="skill-detail space-y-4">
            <div className="border-b border-kw-border pb-6 space-y-3">
              <h3 className="text-2xl font-semibold tracking-tight">
                {current.name}
              </h3>
              <p className="text-base leading-relaxed">{current.description}</p>
              {custom && (
                <>
                  {<p>{label("customSource")}</p>}
                  {btn(
                    "editCustom",
                    () => {
                      setCustomId(custom.id);
                      setCustomDescription(custom.description);
                      setCustomCategory(custom.category || "other");
                      setCustomBody(custom.body);
                      setEditing(true);
                    },
                    false,
                    "outline",
                  )}
                </>
              )}
              {forked && <p role="status">{label("customizedNotice")}</p>}
              {!custom &&
                inCatalog(selected) &&
                btn("forkSkill", () => void forkSkill(), !!busy, "outline")}
              {forked &&
                btn(
                  "restoreOfficial",
                  () => setRestoring(true),
                  !!busy,
                  "outline",
                )}
            </div>
            <p>
              {current.version} · {current.agents.join(", ")}
            </p>
            {current.agents
              .filter(
                (a): a is Agent =>
                  a === "codex" ||
                  a === "claude" ||
                  a === "claude-code" ||
                  a === "workbuddy",
              )
              .map((a) => (
                <label key={a} className="mr-4">
                  <input
                    type="radio"
                    checked={agent === a}
                    disabled={!available(a)}
                    onChange={() => {
                      setTarget(a);
                      viewRevision.current++;
                      setResetting(false);
                      setResetReport(undefined);
                      setRemoving(false);
                    }}
                  />{" "}
                  {a} {!available(a) && label("unavailable")}
                </label>
              ))}
            {agent === "claude-code" && !data?.clients.claude_code && (
              <p role="status">{label("claudeCodeNotDetected")}</p>
            )}
            {agent === "workbuddy" && !data?.clients.workbuddy && (
              <p role="status">{label("workbuddyNotDetected")}</p>
            )}
            {btn(
              "detect",
              () => {
                recheckMcp();
                void run("detect", load);
              },
              !!busy,
            )}
            {agent !== "claude" && (
              <p>
                {label(
                  agent === "codex"
                    ? "codexSkillGuide"
                    : agent === "workbuddy"
                      ? "workbuddySkillGuide"
                      : "claudeCodeSkillGuide",
                )}
              </p>
            )}
            {agent === "codex" && (
              <p>
                {label(
                  installed
                    ? "installed"
                    : data?.records.codex[selected]
                      ? "changed"
                      : "notInstalled",
                )}
              </p>
            )}
            {agent === "claude-code" && (
              <p>
                {label(
                  ccInstalled
                    ? "installed"
                    : ccRegistered
                      ? "changed"
                      : "notInstalled",
                )}
              </p>
            )}
            {agent === "workbuddy" && (
              <p>
                {label(
                  wbInstalled
                    ? "installed"
                    : wbRegistered
                      ? "changed"
                      : "notInstalled",
                )}
              </p>
            )}
            {current.mcp.length > 0 && (
              <p>
                {label(mcpLabel(mcp?.[mcpClient]))} {label("mcp")}{" "}
                {btn("settings", () => setSettings(true))}
              </p>
            )}
            {data?.records.codex[selected] && !installed && (
              <p>
                {label("changed")} {data.records.codex[selected].location}
              </p>
            )}
            {!catalogued && <p>{label("removed")}</p>}
            {agent === "codex" &&
              catalogued &&
              !officialBlocked &&
              ((!installed && !reg?.codexResettable) ||
                (installed && reg?.codexUpdate)) &&
              btn(
                installed ? "update" : "install",
                () => void action("install"),
                !!busy,
                "outline",
              )}
            {agent === "codex" &&
              catalogued &&
              !officialBlocked &&
              installed &&
              reg?.codex &&
              reg.codexLinked === false &&
              btn(
                "migrateSkill",
                () => void action("install"),
                !!busy,
                "outline",
              )}
            {agent === "codex" &&
              (data?.records.codex[selected] || (custom && reg?.codex)) &&
              btn(
                "uninstall",
                () => void action("uninstall"),
                !!busy || !(installed || reg?.codexLinked),
              )}
            {agent === "claude-code" && (
              <>
                {/* Claude Code discovers ~/.claude/skills live, so no guide or
                  restart step is needed after an install. */}
                {catalogued &&
                  !officialBlocked &&
                  ((!ccInstalled && !reg?.claudeCodeResettable) ||
                    (ccInstalled && reg?.claudeCodeUpdate)) &&
                  btn(
                    ccInstalled || ccRegistered ? "update" : "install",
                    () => void action("install-claude-code"),
                    !!busy,
                    "outline",
                  )}
                {ccRegistered &&
                  btn(
                    "uninstall",
                    () => void action("uninstall-claude-code"),
                    !!busy || !(ccInstalled || reg?.claudeCodeLinked),
                  )}
                {catalogued &&
                  ccInstalled &&
                  reg?.claudeCodeLinked === false &&
                  btn(
                    "migrateSkill",
                    () => void action("install-claude-code"),
                    !!busy,
                    "outline",
                  )}
              </>
            )}
            {agent === "workbuddy" && (
              <>
                {/* WorkBuddy reads ~/.workbuddy/skills at session start, so the
                  skill applies in a new session. */}
                {catalogued &&
                  !officialBlocked &&
                  ((!wbInstalled && !reg?.workbuddyResettable) ||
                    (wbInstalled && reg?.workbuddyUpdate)) &&
                  btn(
                    wbInstalled || wbRegistered ? "update" : "install",
                    () => void action("install-workbuddy"),
                    !!busy,
                    "outline",
                  )}
                {wbRegistered &&
                  btn(
                    "uninstall",
                    () => void action("uninstall-workbuddy"),
                    !!busy || !(wbInstalled || reg?.workbuddyLinked),
                  )}
                {catalogued &&
                  !officialBlocked &&
                  wbInstalled &&
                  reg?.workbuddyLinked === false &&
                  btn(
                    "migrateSkill",
                    () => void action("install-workbuddy"),
                    !!busy,
                    "outline",
                  )}
              </>
            )}
            {/* Any client that cannot be wired up by code (for example Doubao)
              installs the Skill by hand: export the ZIP here, then upload it
              inside that app. Not tied to a detected client, so it is always
              available for a catalogued Skill. */}
            {catalogued && (
              <div className="space-y-2 border-t border-kw-border pt-4">
                <h4 className="text-sm font-semibold">
                  {label("manualTitle")}
                </h4>
                <p>{label("manualGuide")}</p>
                {btn(
                  data?.newZips.includes(selected) ? "newZip" : "export",
                  () => void action("export"),
                  !!busy,
                  "outline",
                )}
                {exported && (
                  <p>
                    {exported.skill.version} · {exported.location}
                  </p>
                )}
                {exported &&
                  btn(
                    "removeExport",
                    () => setRemoving(true),
                    !!busy,
                    "outline",
                  )}
              </div>
            )}
            {canReset && btn("reset", () => setResetting(true), !!busy)}
            {resetReport && (
              <p role="status">
                {resetReport.backups.length
                  ? t("listen.skills.resetDone", {
                      paths: resetReport.backups.join(", "),
                    })
                  : label("resetDoneNoBackup")}
              </p>
            )}
            {!custom && <OfficialPrompt key={current.sha256} skill={current} />}
            <Modal
              isOpen={resetting && !!canReset}
              label={label("reset")}
              onClose={() => setResetting(false)}
              className="w-96 max-w-[90vw] p-5"
            >
              <h4 className="font-kw-display pr-6 text-sm font-semibold text-kw-text-primary">
                {label("reset")}
              </h4>
              <p className="mt-2 text-xs text-kw-text-secondary">
                {label("resetWarning")}
              </p>
              <div className="mt-4 flex justify-end gap-2">
                {btn("cancel", () => setResetting(false))}
                {btn(
                  "reset",
                  () => {
                    setResetting(false);
                    setResetReport(undefined);
                    const revision = viewRevision.current;
                    void run("reset", async () => {
                      const report = await invoke<ResetReport>(
                        "reset_listen_skill",
                        { id: selected, agent },
                      );
                      if (revision === viewRevision.current)
                        setResetReport(report);
                    });
                  },
                  !!busy,
                )}
              </div>
            </Modal>
            {/* Removing an export deletes the ZIP and its record, so it is an
              explicit user decision (spec: Claude export deregistration). */}
            <Modal
              isOpen={removing}
              label={label("removeExport")}
              onClose={() => setRemoving(false)}
              className="w-96 max-w-[90vw] p-5"
            >
              <h4 className="font-kw-display pr-6 text-sm font-semibold text-kw-text-primary">
                {label("removeExport")}
              </h4>
              <p className="mt-2 text-xs text-kw-text-secondary">
                {label("removeExportWarning")}
              </p>
              <div className="mt-4 flex justify-end gap-2">
                <KiwordButton
                  size="sm"
                  variant="outline"
                  onClick={() => setRemoving(false)}
                >
                  {label("cancel")}
                </KiwordButton>
                <KiwordButton
                  size="sm"
                  onClick={() => {
                    setRemoving(false);
                    void action("remove-export");
                  }}
                >
                  {label("removeExport")}
                </KiwordButton>
              </div>
            </Modal>
            {/* Restoring drops the user's own copy and reconnects the official
              version, so it asks for confirmation and lists the clients it
              will re-link. */}
            <Modal
              isOpen={restoring && forked}
              label={label("restoreOfficial")}
              onClose={() => setRestoring(false)}
              className="w-96 max-w-[90vw] p-5"
            >
              <h4 className="font-kw-display pr-6 text-sm font-semibold text-kw-text-primary">
                {label("restoreOfficial")}
              </h4>
              <p className="mt-2 text-xs text-kw-text-secondary">
                {label("restoreWarning")}
              </p>
              <div className="mt-4 flex justify-end gap-2">
                {btn("cancel", () => setRestoring(false))}
                {btn(
                  "restoreOfficial",
                  () => {
                    setRestoring(false);
                    const revision = viewRevision.current;
                    void run("restore", async () => {
                      await invoke("restore_listen_skill", { id: selected });
                      if (revision === viewRevision.current) select("");
                    });
                  },
                  !!busy,
                )}
              </div>
            </Modal>
          </div>
        ) : (
          <>
            <nav className="skill-nav" aria-label={label("title")}>
              <div className="skill-nav-tabs">
                {btn("browse", () => {
                  setMine(false);
                  setCategory("");
                })}
                {btn("mine", () => {
                  setMine(true);
                  setCategory("");
                })}
              </div>
              {/* Creating a Skill is an action, not a third view, so it sits at
                  the far end as the list's one primary control. */}
              <KiwordButton
                className="gap-1.5"
                onClick={() => {
                  select("");
                  setCustomId("");
                  setCustomDescription("");
                  setCustomCategory("other");
                  setCustomBody("");
                  setEditing(true);
                }}
              >
                <Plus className="h-4 w-4" aria-hidden="true" />
                {label("newCustom")}
              </KiwordButton>
            </nav>
            {mine && data?.customDir && (
              // The user's own Skills are plain files, so the folder can be
              // handed to another agent to edit and improve them.
              <p className="skill-custom-dir">
                {label("customDirHint")} <code>{data.customDir}</code>
              </p>
            )}
            {updateReport && (
              <>
                <p role="status">
                  {t("listen.skills.updateAllDone", {
                    count: updateReport.updated.length,
                  })}
                </p>
                {updateReport.failed.map(({ id, message }) => (
                  <p key={id} role="alert">
                    {t("listen.skills.updateAllFailed", { id, message })}
                  </p>
                ))}
              </>
            )}
            <div className="skill-filters flex flex-wrap gap-3">
              <label className="skill-search">
                <Search size={16} aria-hidden="true" />
                <input
                  aria-label={label("search")}
                  placeholder={label("search")}
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                />
              </label>
              <select
                aria-label={label("category")}
                value={category}
                onChange={(e) => setCategory(e.target.value)}
              >
                <option value="">{label("category")}</option>
                {data?.cache?.catalog.categories.map((c) => (
                  <option key={c} value={c}>
                    {t("listen.skills." + c, { defaultValue: c })}
                    {categoryHasUpdate(c) && UPDATE_MARKER}
                  </option>
                ))}
              </select>
              <select
                aria-label={label("status")}
                value={filter}
                onChange={(e) => setFilter(e.target.value)}
              >
                {["", "installed", "custom", "update", "export"].map((f) => (
                  <option key={f} value={f}>
                    {label(f || "status")}
                  </option>
                ))}
              </select>
            </div>
            {!filtered.length &&
              (data?.cache ||
                (!!data && !refreshing && !error && !problem)) && (
                <div className="skill-empty">
                  <Search className="h-5 w-5" aria-hidden="true" />
                  <p>{label(data?.cache ? "empty" : "offline")}</p>
                  {query && btn("clear", () => setQuery(""))}
                </div>
              )}
            {[...new Set(filtered.map(groupKey))]
              .sort((a, b) => groupRank(a) - groupRank(b))
              .map((group) => (
                <div key={group} className="pt-5">
                  <div className="mb-3 flex items-center gap-2">
                    <h3 className="text-sm font-semibold">
                      {groupHeading(group)}
                    </h3>
                    <span className="skill-group-count">
                      {filtered.filter((s) => groupKey(s) === group).length}
                    </span>
                  </div>
                  <div className="skill-list">
                    {filtered
                      .filter((s) => groupKey(s) === group)
                      .map((s) => (
                        <button
                          key={s.id}
                          onClick={() => {
                            setTarget(undefined);
                            setPreview(s.id);
                          }}
                          className="skill-row"
                        >
                          <div className="skill-row-copy">
                            <strong className="text-sm">
                              {s.name}
                              {data?.updates.includes(s.id) && (
                                // Chat-list style dot: marks a skill with a newer
                                // catalog version so the user opens it to update.
                                <span
                                  className="skill-update-dot"
                                  role="img"
                                  aria-label={label("update")}
                                  title={label("update")}
                                />
                              )}
                            </strong>
                            <p className="mt-1 line-clamp-2 text-sm opacity-70">
                              {s.description}
                            </p>
                          </div>
                          {!mine && customIds.has(s.id) && (
                            // The user already keeps their own version of this
                            // official Skill, so the official entry is only a
                            // reference here.
                            <span className="skill-badge">
                              {label("customized")}
                            </span>
                          )}
                          <span className="skill-clients justify-end">
                            {s.agents.map((a) => (
                              <span
                                key={a}
                                className={cn(
                                  "skill-client",
                                  clientInstalled(s.id, a) && "skill-client-on",
                                )}
                                title={label(
                                  clientInstalled(s.id, a)
                                    ? a === "claude"
                                      ? "exported"
                                      : "installed"
                                    : "notInstalled",
                                )}
                              >
                                {clientInstalled(s.id, a) && (
                                  <Check size={12} aria-hidden="true" />
                                )}
                                {a}
                              </span>
                            ))}
                          </span>
                          <span className="skill-row-state">
                            {!listed.some((l) => l.id === s.id) &&
                              label("removed")}
                          </span>
                          <ChevronRight size={16} aria-hidden="true" />
                        </button>
                      ))}
                  </div>
                </div>
              ))}
          </>
        )}
        {/* Row click opens this lightweight preview: it shows what the skill
          does and installs it in one click, while "Details" keeps the full
          management view (client choice, MCP, exports, resets). */}
        {previewSkill && (
          <Modal
            isOpen
            label={label("preview")}
            onClose={() => setPreview("")}
            className="w-[30rem] max-w-[92vw] p-6"
          >
            <div className="space-y-2">
              <h4 className="font-kw-display pr-6 text-lg font-semibold text-kw-text-primary">
                {previewSkill.name}
              </h4>
              <p className="text-sm leading-relaxed text-kw-text-secondary">
                {previewSkill.description}
              </p>
              <p className="text-xs text-kw-text-muted">
                {previewSkill.version}
              </p>
              {previewForked && (
                // The user keeps their own copy of this official id, so the
                // preview only describes it instead of offering an install.
                <p className="text-xs text-kw-text-muted">
                  {label("customizedNotice")}
                </p>
              )}
              <div className="skill-clients pt-1">
                {previewSkill.agents.map((a) => (
                  <span
                    key={a}
                    className={cn(
                      "skill-client",
                      clientInstalled(previewSkill.id, a) && "skill-client-on",
                    )}
                    title={label(
                      clientInstalled(previewSkill.id, a)
                        ? a === "claude"
                          ? "exported"
                          : "installed"
                        : "notInstalled",
                    )}
                  >
                    {clientInstalled(previewSkill.id, a) && (
                      <Check size={12} aria-hidden="true" />
                    )}
                    {a}
                  </span>
                ))}
              </div>
            </div>
            <div className="mt-5 flex flex-wrap items-center justify-end gap-2">
              {btn(
                "details",
                () => {
                  select(preview, target);
                  setPreview("");
                },
                false,
                "outline",
              )}
              {previewAgent && (
                <div className="inline-flex items-stretch">
                  <KiwordButton
                    className={
                      previewAgents.length > 1 ? "rounded-e-none" : undefined
                    }
                    disabled={
                      !!busy ||
                      previewForked ||
                      (previewAgent !== "claude" &&
                        (previewReset ||
                          (previewAgentInstalled && !previewUpdate)))
                    }
                    onClick={() =>
                      void previewAction(
                        previewAgent === "codex"
                          ? "install"
                          : previewAgent === "claude-code"
                            ? "install-claude-code"
                            : previewAgent === "workbuddy"
                              ? "install-workbuddy"
                              : "export",
                      )
                    }
                  >
                    {t(
                      `listen.skills.${
                        previewAgent === "claude"
                          ? "exportFor"
                          : previewAgentInstalled
                            ? previewUpdate
                              ? "updateFor"
                              : "installedFor"
                            : "installFor"
                      }`,
                      { agent: clientName(previewAgent) },
                    )}
                  </KiwordButton>
                  {previewAgents.length > 1 && (
                    <label className="relative inline-flex w-9 items-center justify-center rounded-e-kw-lg border-s border-kw-white/30 bg-kw-primary-500 text-kw-white hover:bg-kw-primary-600 focus-within:ring-2 focus-within:ring-inset focus-within:ring-kw-white">
                      <ChevronDown size={16} aria-hidden="true" />
                      <select
                        className="absolute inset-0 h-full w-full cursor-pointer bg-kw-bg-input text-kw-text-primary opacity-0 [color-scheme:var(--kw-native-scheme)]"
                        aria-label={label("chooseAgent")}
                        disabled={!!busy}
                        value={previewAgent}
                        onChange={(event) =>
                          setTarget(
                            previewAgents.find((a) => a === event.target.value),
                          )
                        }
                      >
                        {previewAgents.map((a) => (
                          <option
                            key={a}
                            value={a}
                            className="bg-kw-bg-input text-kw-text-primary"
                          >
                            {clientName(a)}
                          </option>
                        ))}
                      </select>
                    </label>
                  )}
                </div>
              )}
            </div>
          </Modal>
        )}
        {(busy || (!data?.cache && refreshing)) && (
          <p role="status">{label("working")}</p>
        )}
      </div>
    </section>
  );
}
