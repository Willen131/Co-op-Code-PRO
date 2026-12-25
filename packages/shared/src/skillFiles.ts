import type * as Path from "effect/Path";

export const DISABLED_SKILL_SUFFIX = ".coop-disabled";
export const MANAGED_SKILLS_REGISTRY_FILENAME = "coop-managed-skills.json";
export const BUNDLED_FILES_LIMIT = 50;
export const BUNDLED_SCAN_CAP = 500;
export const BUNDLED_MAX_DEPTH = 8;

export const HOME_SKILL_ROOTS = [
  ".codex/skills",
  ".claude/skills",
  ".agents/skills",
  ".gemini/skills",
  ".gemini/config/skills",
  ".gemini/antigravity-cli/skills",
  ".config/opencode/skills",
  ".opencode/skills",
  ".cursor/skills",
  ".claw/skills",
  ".factory/skills",
] as const;
export const PROJECT_SKILL_ROOTS = [
  ".codex/skills",
  ".claude/skills",
  ".agents/skills",
  ".gemini/skills",
  ".agent/skills",
  ".opencode/skills",
  ".cursor/skills",
  ".claw/skills",
  ".factory/skills",
] as const;

export const isProtectedSkillScope = (scope?: string) =>
  /^(system|plugin|app|builtin|admin|managed)$/i.test(scope ?? "");

export const isUncPath = (value: string) => /^[\\/]{2}/.test(value);
export const hasDotDotSegment = (value: string) => value.split(/[\\/]/).includes("..");
export const isWithinRoot = (
  path: Pick<Path.Path, "relative" | "isAbsolute" | "sep">,
  candidate: string,
  root: string,
) => {
  const relative = path.relative(root, candidate);
  return relative !== ".." && !relative.startsWith(".." + path.sep) && !path.isAbsolute(relative);
};

export const isExcludedSkillEntry = (name: string) => /^(?:\.git|node_modules)$/i.test(name);
export const isSkillDocument = (name: string) => /^skill\.md(?:\.coop-disabled)?$/i.test(name);

const FRONTMATTER_PATTERN = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/;
export function parseSkillMarkdown(rawContent: string) {
  const match = rawContent.match(FRONTMATTER_PATTERN);
  const frontmatter = match?.[1] ?? "";
  const bodyMarkdown = match
    ? rawContent.slice(match[0].length).trimStart()
    : rawContent.trimStart();
  const descMatch = frontmatter.match(/^description\s*:\s*(.+)$/m);
  let fallbackDescription = descMatch?.[1]?.trim() ?? "";
  if (
    (fallbackDescription.startsWith('"') && fallbackDescription.endsWith('"')) ||
    (fallbackDescription.startsWith("'") && fallbackDescription.endsWith("'"))
  ) {
    fallbackDescription = fallbackDescription.slice(1, -1).trim();
  }
  return { bodyMarkdown, fallbackDescription };
}
