// Skills available in Agent Chat, modeled on the Agent Command Bar.
//
// Listen installs skills for Codex and Claude Code only, each with its own
// invocation syntax: Codex reads `$<id>` and Claude Code reads `/<id>`. The
// registration flags mark which skills are installed and verified for each
// agent, so only skills the agent can resolve are offered.

import type { SkillRegistration, SkillSnapshot } from "@/bindings";

export interface AgentSkill {
  /** Skill id used to build the agent's invocation. */
  id: string;
  /** Display name; custom skills show their invocation. */
  name: string;
  description: string;
}

interface AgentSkillSyntax {
  /** Registration flag that marks the skill installed and verified. */
  flag: keyof Pick<SkillRegistration, "codexIntact" | "claudeCodeIntact">;
  invoke: (id: string) => string;
}

const SKILL_SYNTAX: Record<string, AgentSkillSyntax> = {
  claude: { flag: "claudeCodeIntact", invoke: (id) => `/${id}` },
  codex: { flag: "codexIntact", invoke: (id) => `$${id}` },
};

/** The skill invocation syntax for an agent, or `null` when it has none. */
export function agentSkillSyntax(agentId: string): AgentSkillSyntax | null {
  return SKILL_SYNTAX[agentId] ?? null;
}

/** Builds the agent's invocation for a skill id. */
export function invokeSkill(agentId: string, skillId: string): string {
  return agentSkillSyntax(agentId)?.invoke(skillId) ?? skillId;
}

/** Skills installed and verified for one agent, in catalog order. */
export function installedSkillsForAgent(
  snapshot: SkillSnapshot | undefined,
  agentId: string,
): AgentSkill[] {
  const syntax = agentSkillSyntax(agentId);
  if (!syntax || !snapshot) return [];
  const catalog: AgentSkill[] = (snapshot.cache?.catalog.skills ?? []).map(
    (skill) => ({
      id: skill.id,
      name: skill.name,
      description: skill.description,
    }),
  );
  const custom: AgentSkill[] = snapshot.customSkills.map((skill) => ({
    id: skill.id,
    name: syntax.invoke(skill.id),
    description: skill.description,
  }));
  return [...catalog, ...custom].filter(
    (entry) => !!snapshot.registrations?.[entry.id]?.[syntax.flag],
  );
}

/** Case-insensitive match on skill id or display name. */
export function matchSkills(skills: AgentSkill[], query: string): AgentSkill[] {
  const needle = query.trim().toLowerCase();
  if (needle === "") return skills;
  return skills.filter(
    (skill) =>
      skill.id.toLowerCase().includes(needle) ||
      skill.name.toLowerCase().includes(needle),
  );
}

export interface SkillMention {
  /** Index of the `@` that opened the mention in the draft. */
  start: number;
  /** Text typed after `@` up to the caret. */
  query: string;
}

/** Finds the `@skill` token the caret is inside, or `null`. */
export function findSkillMention(
  text: string,
  caret: number,
): SkillMention | null {
  const before = text.slice(0, Math.max(0, Math.min(caret, text.length)));
  const at = before.lastIndexOf("@");
  if (at < 0) return null;
  // Ignore emails and word-attached @ signs, but keep CJK prefixes working.
  if (at > 0 && /[A-Za-z0-9._%+-]/.test(before[at - 1])) return null;
  const query = before.slice(at + 1);
  if (/\s/.test(query)) return null;
  return { start: at, query };
}

/** Replaces the active `@query` token, or inserts at `caret`, with the
 *  agent's invocation plus a trailing space. */
export function insertSkillInvocation(
  draft: string,
  caret: number,
  agentId: string,
  skillId: string,
  mention: SkillMention | null,
): { value: string; caret: number } {
  const invocation = `${invokeSkill(agentId, skillId)} `;
  if (mention) {
    const before = draft.slice(0, mention.start);
    const end = mention.start + 1 + mention.query.length;
    const after = draft.slice(end);
    return {
      value: before + invocation + after,
      caret: (before + invocation).length,
    };
  }
  const index = Math.max(0, Math.min(caret, draft.length));
  const before = draft.slice(0, index);
  const after = draft.slice(index);
  const lead = before !== "" && !/\s$/.test(before) ? " " : "";
  const inserted = lead + invocation;
  return {
    value: before + inserted + after,
    caret: (before + inserted).length,
  };
}
