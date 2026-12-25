import {
  DEFAULT_MEMORY_MAX_BYTES,
  GLOBAL_MEMORY_FILENAME,
  MAX_CONFIGURABLE_MEMORY_MAX_BYTES,
  MIN_MEMORY_MAX_BYTES,
  nearMemoryLimitBytes,
  parseProjectMemoryEntries,
  serializeProjectMemoryEntries,
  truncateUtf8LinesToMaxBytes,
  utf8ByteLength,
  type MemoryScope,
  type ProjectId,
  type ProjectMemoryEntry,
  type ServerSettingsPatch,
} from "@coop-code/contracts";

export type ProjectMemoryEditorMode = "cards" | "markdown";
type ProjectMemoryBudgetStatus = "normal" | "near_limit" | "exceeded";

export const GLOBAL_MEMORY_SELECT_VALUE = "__global__";
export const MEMORY_CAPACITY_PRESETS = [2_048, 4_096, 8_192, 16_384, 32_768, 65_536] as const;
const LARGE_MEMORY_CAPACITY_THRESHOLD_BYTES = 32_768;

export function isPresetMemoryCapacity(bytes: number): boolean {
  return (MEMORY_CAPACITY_PRESETS as ReadonlyArray<number>).includes(bytes);
}

export function isLargeMemoryCapacityTier(maxBytes: number): boolean {
  return maxBytes >= LARGE_MEMORY_CAPACITY_THRESHOLD_BYTES;
}

export function formatMemoryCapacityKb(bytes: number): string {
  return bytes % 1_024 === 0 ? `${bytes / 1_024} KB` : `${(bytes / 1_024).toFixed(1)} KB`;
}

export function parseCustomMemoryCapacityKb(raw: string): number | null {
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const kb = Number(trimmed);
  const bytes = kb * 1_024;
  if (
    !Number.isSafeInteger(bytes) ||
    bytes < MIN_MEMORY_MAX_BYTES ||
    bytes > MAX_CONFIGURABLE_MEMORY_MAX_BYTES
  ) {
    return null;
  }
  return bytes;
}

export function buildMemoryScopeEnabledPatch(
  scope: MemoryScope,
  enabled: boolean,
): ServerSettingsPatch {
  if (scope.kind === "global") {
    return { globalMemoryEnabled: enabled };
  }
  return { projectMemoryEnabled: { [scope.projectId]: enabled } };
}

export function resolveSelectedMemoryScope(input: {
  readonly selectedOverride: string | null;
  readonly scopedProjectId: ProjectId | null;
  readonly projectIds: ReadonlyArray<ProjectId>;
}): MemoryScope {
  if (input.selectedOverride === GLOBAL_MEMORY_SELECT_VALUE) {
    return { kind: "global" };
  }
  if (input.selectedOverride !== null) {
    const matched = input.projectIds.find((id) => id === input.selectedOverride);
    if (matched) return { kind: "project", projectId: matched };
  }
  if (input.scopedProjectId !== null) {
    const matchedScoped = input.projectIds.find((id) => id === input.scopedProjectId);
    if (matchedScoped) return { kind: "project", projectId: matchedScoped };
  }
  return { kind: "global" };
}

export interface ProjectMemoryBudget {
  readonly byteLength: number;
  readonly maxBytes: number;
  readonly nearLimitBytes: number;
  readonly percentage: number;
  readonly status: ProjectMemoryBudgetStatus;
  readonly excessBytes: number;
}

export function computeProjectMemoryBudget(
  content: string,
  maxBytes = DEFAULT_MEMORY_MAX_BYTES,
): ProjectMemoryBudget {
  const effectiveMaxBytes = Math.max(MIN_MEMORY_MAX_BYTES, maxBytes);
  const byteLength = utf8ByteLength(content);
  const nearLimitBytes = nearMemoryLimitBytes(effectiveMaxBytes);
  const percentage = Math.min(100, Math.round((byteLength / effectiveMaxBytes) * 100));
  const status: ProjectMemoryBudgetStatus =
    byteLength > effectiveMaxBytes
      ? "exceeded"
      : byteLength >= nearLimitBytes
        ? "near_limit"
        : "normal";
  return {
    byteLength,
    maxBytes: effectiveMaxBytes,
    nearLimitBytes,
    percentage,
    status,
    excessBytes: Math.max(0, byteLength - effectiveMaxBytes),
  };
}

export interface ProjectMemoryCard {
  readonly id: string;
  readonly text: string;
}

export function markdownToCards(markdown: string): ProjectMemoryCard[] {
  return parseProjectMemoryEntries(markdown).map((entry: ProjectMemoryEntry) => ({
    id: entry.id,
    text: entry.text,
  }));
}

export function cardsToMarkdown(cards: ReadonlyArray<ProjectMemoryCard>): string {
  return serializeProjectMemoryEntries(cards);
}

function nextMemoryCardId(cards: ReadonlyArray<ProjectMemoryCard>): string {
  const used = new Set(cards.map((card) => card.id));
  let counter = cards.length + 1;
  while (used.has(`mem-${counter}`)) counter += 1;
  return `mem-${counter}`;
}

export function appendCard(
  cards: ReadonlyArray<ProjectMemoryCard>,
  rawText: string,
): ProjectMemoryCard[] {
  const cleaned = rawText.replace(/\s+/g, " ").trim();
  if (!cleaned) return [...cards];
  return [...cards, { id: nextMemoryCardId(cards), text: cleaned }];
}

export function updateCard(
  cards: ReadonlyArray<ProjectMemoryCard>,
  id: string,
  text: string,
): ProjectMemoryCard[] {
  return cards.map((card) => (card.id === id ? { ...card, text } : card));
}

export function removeCard(
  cards: ReadonlyArray<ProjectMemoryCard>,
  id: string,
): ProjectMemoryCard[] {
  return cards.filter((card) => card.id !== id);
}

export function moveCard(
  cards: ReadonlyArray<ProjectMemoryCard>,
  index: number,
  direction: -1 | 1,
): ProjectMemoryCard[] {
  const nextIndex = index + direction;
  if (index < 0 || index >= cards.length || nextIndex < 0 || nextIndex >= cards.length) {
    return [...cards];
  }
  const copy = [...cards];
  const [item] = copy.splice(index, 1);
  copy.splice(nextIndex, 0, item!);
  return copy;
}

export function trimMemoryToMaxBytes(
  markdown: string,
  maxBytes = DEFAULT_MEMORY_MAX_BYTES,
): string {
  return truncateUtf8LinesToMaxBytes(markdown, maxBytes);
}

export function buildMemoryExportFilename(scope: MemoryScope, projectTitle?: string): string {
  if (scope.kind === "global") return GLOBAL_MEMORY_FILENAME;
  return buildProjectMemoryExportFilename(projectTitle, scope.projectId);
}

export function buildProjectMemoryExportFilename(
  projectTitle: string | undefined,
  projectId: string,
): string {
  const raw = projectTitle?.trim() || projectId;
  const sanitized = raw
    .replace(/[/\\?%*:|"<>]+/g, "-")
    .replace(/\s+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^[-.]+|[-.]+$/g, "");
  return `${sanitized || projectId}.md`;
}
