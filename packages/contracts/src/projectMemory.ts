import * as Schema from "effect/Schema";

import {
  IsoDateTime,
  NonNegativeInt,
  ProjectId,
  ThreadId,
  TrimmedNonEmptyString,
} from "./baseSchemas.ts";

export const DEFAULT_MEMORY_MAX_BYTES = 4_096;
export const MIN_MEMORY_MAX_BYTES = 1_024;
export const MAX_CONFIGURABLE_MEMORY_MAX_BYTES = 65_536;
export const MAX_PROJECT_MEMORY_BYTES = 4_096;
export const NEAR_LIMIT_PROJECT_MEMORY_BYTES = 3_584;
export const GLOBAL_MEMORY_FILENAME = "_global.md";

export const MemoryMaxBytes = Schema.Int.check(
  Schema.isBetween({
    minimum: MIN_MEMORY_MAX_BYTES,
    maximum: MAX_CONFIGURABLE_MEMORY_MAX_BYTES,
  }),
);
export type MemoryMaxBytes = typeof MemoryMaxBytes.Type;

export const MemoryScope = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("global") }),
  Schema.Struct({ kind: Schema.Literal("project"), projectId: ProjectId }),
]);
export type MemoryScope = typeof MemoryScope.Type;

export function resolveMemoryScope(input: {
  readonly scope?: MemoryScope | undefined;
  readonly projectId?: ProjectId | undefined;
}): MemoryScope | undefined {
  if (input.scope !== undefined) return input.scope;
  if (input.projectId !== undefined) return { kind: "project", projectId: input.projectId };
  return undefined;
}

export function isMemoryScopeEnabled(
  settings:
    | {
        readonly globalMemoryEnabled?: boolean | undefined;
        readonly projectMemoryEnabled?: Readonly<Record<string, boolean>> | undefined;
      }
    | undefined,
  scope: MemoryScope,
): boolean {
  if (scope.kind === "global") {
    return settings?.globalMemoryEnabled ?? true;
  }
  return settings?.projectMemoryEnabled?.[scope.projectId] ?? true;
}

export function nearMemoryLimitBytes(maxBytes: number): number {
  return Math.floor(maxBytes * 0.875);
}

export const ProjectMemoryEntry = Schema.Struct({
  id: TrimmedNonEmptyString,
  text: TrimmedNonEmptyString,
});
export type ProjectMemoryEntry = typeof ProjectMemoryEntry.Type;

export const ProjectMemoryGetInput = Schema.Struct({
  scope: Schema.optional(MemoryScope),
  projectId: Schema.optional(ProjectId),
});
export type ProjectMemoryGetInput = typeof ProjectMemoryGetInput.Type;

export const ProjectMemoryGetResult = Schema.Struct({
  scope: MemoryScope,
  projectId: Schema.NullOr(ProjectId),
  content: Schema.String,
  entries: Schema.Array(ProjectMemoryEntry),
  byteLength: NonNegativeInt,
  maxBytes: NonNegativeInt,
  nearLimit: Schema.Boolean,
  overLimit: Schema.Boolean,
  updatedAt: Schema.NullOr(IsoDateTime),
});
export type ProjectMemoryGetResult = typeof ProjectMemoryGetResult.Type;

export const ProjectMemorySaveInput = Schema.Struct({
  scope: Schema.optional(MemoryScope),
  projectId: Schema.optional(ProjectId),
  content: Schema.String,
  truncateToMaxBytes: Schema.optional(Schema.Boolean),
});
export type ProjectMemorySaveInput = typeof ProjectMemorySaveInput.Type;

export const ProjectMemorySaveResult = Schema.Struct({
  scope: MemoryScope,
  projectId: Schema.NullOr(ProjectId),
  content: Schema.String,
  entries: Schema.Array(ProjectMemoryEntry),
  byteLength: NonNegativeInt,
  maxBytes: NonNegativeInt,
  nearLimit: Schema.Boolean,
  overLimit: Schema.Boolean,
  truncated: Schema.Boolean,
  updatedAt: IsoDateTime,
});
export type ProjectMemorySaveResult = typeof ProjectMemorySaveResult.Type;

export const ProjectMemoryPromoteToGlobalInput = Schema.Struct({
  sourceProjectId: ProjectId,
  text: TrimmedNonEmptyString,
});
export type ProjectMemoryPromoteToGlobalInput = typeof ProjectMemoryPromoteToGlobalInput.Type;

export const ProjectMemoryPromoteToGlobalResult = Schema.Struct({
  alreadyExists: Schema.Boolean,
  globalMemory: ProjectMemoryGetResult,
});
export type ProjectMemoryPromoteToGlobalResult = typeof ProjectMemoryPromoteToGlobalResult.Type;

export const ProjectMemoryExtractInput = Schema.Struct({
  projectId: ProjectId,
  threadId: ThreadId,
});
export type ProjectMemoryExtractInput = typeof ProjectMemoryExtractInput.Type;

export const ProjectMemoryExtractResult = Schema.Struct({
  projectId: ProjectId,
  threadId: ThreadId,
  candidates: Schema.Array(TrimmedNonEmptyString),
  existingContent: Schema.String,
  existingByteLength: NonNegativeInt,
  globalExistingContent: Schema.String,
  globalExistingByteLength: NonNegativeInt,
  maxBytes: NonNegativeInt,
  nearLimit: Schema.Boolean,
  wouldExceedLimit: Schema.Boolean,
});
export type ProjectMemoryExtractResult = typeof ProjectMemoryExtractResult.Type;

export class ProjectMemoryError extends Schema.TaggedError<ProjectMemoryError>()(
  "ProjectMemoryError",
  {
    message: Schema.String,
    projectId: Schema.optional(ProjectId),
    cause: Schema.optional(Schema.Defect()),
  },
) {}

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8", { fatal: false });

export function utf8ByteLength(text: string): number {
  return textEncoder.encode(text).byteLength;
}

export function truncateUtf8ToMaxBytes(text: string, maxBytes = DEFAULT_MEMORY_MAX_BYTES): string {
  const bytes = textEncoder.encode(text);
  if (bytes.byteLength <= maxBytes) return text;
  let end = maxBytes;
  while (end > 0 && (bytes[end]! & 0b1100_0000) === 0b1000_0000) {
    end -= 1;
  }
  return textDecoder.decode(bytes.subarray(0, end)).trimEnd();
}

export function truncateUtf8LinesToMaxBytes(
  text: string,
  maxBytes = DEFAULT_MEMORY_MAX_BYTES,
): string {
  if (maxBytes <= 0) return "";
  if (utf8ByteLength(text) <= maxBytes) return text;
  const lines = text.split(/\r?\n/);
  const kept: string[] = [];
  let currentBytes = 0;
  for (const line of lines) {
    const lineBytes = utf8ByteLength(line);
    const needed = kept.length === 0 ? lineBytes : currentBytes + 1 + lineBytes;
    if (needed > maxBytes) {
      if (kept.length === 0) {
        return truncateUtf8ToMaxBytes(line, maxBytes);
      }
      break;
    }
    kept.push(line);
    currentBytes = needed;
  }
  return kept.join("\n").trimEnd();
}

export function parseProjectMemoryEntries(markdown: string): ProjectMemoryEntry[] {
  const lines = markdown.split(/\r?\n/);
  const entries: ProjectMemoryEntry[] = [];
  for (const rawLine of lines) {
    const trimmed = rawLine.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const cleaned = trimmed
      .replace(/^[-*+]\s+/, "")
      .replace(/^\d+\.\s+/, "")
      .trim();
    if (!cleaned) continue;
    entries.push({ id: `mem-${entries.length + 1}`, text: cleaned });
  }
  return entries;
}

export function serializeProjectMemoryEntries(
  entries: ReadonlyArray<Pick<ProjectMemoryEntry, "text">>,
): string {
  const lines = entries
    .map((entry) => entry.text.replace(/\s+/g, " ").trim())
    .filter((line) => line.length > 0)
    .map((line) => `- ${line}`);
  return lines.length > 0 ? `${lines.join("\n")}\n` : "";
}
