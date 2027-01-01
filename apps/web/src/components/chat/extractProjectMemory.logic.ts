import {
  DEFAULT_MEMORY_MAX_BYTES,
  nearMemoryLimitBytes,
  parseProjectMemoryEntries,
  serializeProjectMemoryEntries,
  utf8ByteLength,
} from "@coop-code/contracts";
import { resolveSidebarThreadStatus } from "../Sidebar.logic";
import type { SidebarThreadSummary } from "../../types";

export type CandidateTargetScope = "project" | "global";

export interface EditableMemoryCandidate {
  readonly id: string;
  readonly checked: boolean;
  readonly text: string;
  readonly targetScope?: CandidateTargetScope;
}

export interface MergedMemoryPreview {
  readonly content: string;
  readonly byteLength: number;
  readonly selectedCount: number;
  readonly nearLimit: boolean;
  readonly overLimit: boolean;
}

export interface DualScopeMemoryPreviews {
  readonly maxBytes: number;
  readonly project: MergedMemoryPreview;
  readonly global: MergedMemoryPreview;
  readonly totalSelectedCount: number;
  readonly anyOverLimit: boolean;
  readonly anyNearLimit: boolean;
}

export function canExtractLessonsFromThread(input: {
  readonly isServerThread: boolean;
  readonly hasDraftId: boolean;
  readonly isScratchProject: boolean;
  readonly threadShell: SidebarThreadSummary | null;
}): boolean {
  const { isServerThread, hasDraftId, isScratchProject, threadShell } = input;
  if (!isServerThread || hasDraftId || isScratchProject || threadShell === null) {
    return false;
  }
  if (resolveSidebarThreadStatus(threadShell) !== "ready") {
    return false;
  }
  return threadShell.latestRun?.status === "completed" && threadShell.itemCount > 0;
}

export function createEditableMemoryCandidates(
  candidates: ReadonlyArray<string>,
): EditableMemoryCandidate[] {
  return candidates
    .map((text) => text.replace(/\s+/g, " ").trim())
    .filter((text) => text.length > 0)
    .map((text, index) => ({
      id: `candidate-${index + 1}`,
      checked: true,
      text,
      targetScope: "project",
    }));
}

export function computeMergedProjectMemory(
  existingContent: string,
  candidates: ReadonlyArray<EditableMemoryCandidate>,
  maxBytes = DEFAULT_MEMORY_MAX_BYTES,
): MergedMemoryPreview {
  const existingEntries = parseProjectMemoryEntries(existingContent);
  const seen = new Set(
    existingEntries.map((entry) => entry.text.replace(/\s+/g, " ").trim().toLowerCase()),
  );
  const appended: Array<{ text: string }> = [];
  let selectedCount = 0;

  for (const candidate of candidates) {
    if (!candidate.checked) continue;
    const normalized = candidate.text.replace(/\s+/g, " ").trim();
    if (!normalized) continue;
    selectedCount += 1;
    const key = normalized.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    appended.push({ text: normalized });
  }

  const content = serializeProjectMemoryEntries([...existingEntries, ...appended]);
  const byteLength = utf8ByteLength(content);
  const overLimit = byteLength > maxBytes;
  const nearLimit = !overLimit && byteLength >= nearMemoryLimitBytes(maxBytes);

  return {
    content,
    byteLength,
    selectedCount,
    nearLimit,
    overLimit,
  };
}

export function computeDualScopeMemoryPreviews(input: {
  readonly existingProjectContent: string;
  readonly existingGlobalContent: string;
  readonly candidates: ReadonlyArray<EditableMemoryCandidate>;
  readonly maxBytes?: number;
}): DualScopeMemoryPreviews {
  const maxBytes = input.maxBytes ?? DEFAULT_MEMORY_MAX_BYTES;
  const projectCandidates = input.candidates.filter(
    (item) => (item.targetScope ?? "project") === "project",
  );
  const globalCandidates = input.candidates.filter(
    (item) => (item.targetScope ?? "project") === "global",
  );
  const project = computeMergedProjectMemory(
    input.existingProjectContent,
    projectCandidates,
    maxBytes,
  );
  const global = computeMergedProjectMemory(
    input.existingGlobalContent,
    globalCandidates,
    maxBytes,
  );
  const totalSelectedCount = project.selectedCount + global.selectedCount;
  const anyOverLimit =
    (project.selectedCount > 0 && project.overLimit) ||
    (global.selectedCount > 0 && global.overLimit);
  const anyNearLimit =
    !anyOverLimit &&
    ((project.selectedCount > 0 && project.nearLimit) ||
      (global.selectedCount > 0 && global.nearLimit));

  return {
    maxBytes,
    project,
    global,
    totalSelectedCount,
    anyOverLimit,
    anyNearLimit,
  };
}
