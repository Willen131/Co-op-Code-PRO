import { redoDepth, undoDepth } from "@tiptap/pm/history";
import type { EditorState } from "@tiptap/pm/state";

export type ComposerEditorMode = "rich" | "plain" | "literal";

const MAX_CACHED_COMPOSER_DRAFTS = 24;

interface CachedDraftPayloads {
  readonly value: unknown;
  readonly clear: () => void;
}

interface CachedComposerDraftEntry {
  editorState: EditorState | null;
  mode: ComposerEditorMode | null;
  retained: CachedDraftPayloads | null;
}

const draftHistoryByKey = new Map<string, CachedComposerDraftEntry>();
const mountedDraftCounts = new Map<string, number>();

function touchEntry(key: string, entry: CachedComposerDraftEntry): void {
  draftHistoryByKey.delete(key);
  draftHistoryByKey.set(key, entry);
}

function evictOverflowEntries(): void {
  for (const [key, entry] of draftHistoryByKey) {
    if (draftHistoryByKey.size <= MAX_CACHED_COMPOSER_DRAFTS) return;
    if (mountedDraftCounts.has(key)) continue;
    entry.retained?.clear();
    draftHistoryByKey.delete(key);
  }
}

function deleteEntry(key: string): void {
  const entry = draftHistoryByKey.get(key);
  if (!entry) return;
  entry.retained?.clear();
  draftHistoryByKey.delete(key);
}

/** Keeps a shown draft's chip payloads out of LRU eviction while its live undo can still use them. */
export function markComposerDraftMounted(draftKey: string): () => void {
  mountedDraftCounts.set(draftKey, (mountedDraftCounts.get(draftKey) ?? 0) + 1);
  return () => {
    const count = (mountedDraftCounts.get(draftKey) ?? 1) - 1;
    if (count > 0) mountedDraftCounts.set(draftKey, count);
    else mountedDraftCounts.delete(draftKey);
  };
}

export function getOrCreateComposerDraftPayloads<T>(
  draftKey: string,
  create: () => T,
  clear: (payloads: T) => void,
): T {
  const existing = draftHistoryByKey.get(draftKey);
  if (existing?.retained) {
    touchEntry(draftKey, existing);
    return existing.retained.value as T;
  }
  const payloads = create();
  const entry: CachedComposerDraftEntry = existing ?? {
    editorState: null,
    mode: null,
    retained: null,
  };
  entry.retained = { value: payloads, clear: () => clear(payloads) };
  touchEntry(draftKey, entry);
  evictOverflowEntries();
  return payloads;
}

export function saveComposerDraftEditorState(
  draftKey: string,
  state: EditorState,
  mode: ComposerEditorMode,
): void {
  if (!draftKey) return;
  if (undoDepth(state) === 0 && redoDepth(state) === 0) {
    deleteEntry(draftKey);
    return;
  }
  const entry: CachedComposerDraftEntry = draftHistoryByKey.get(draftKey) ?? {
    editorState: null,
    mode: null,
    retained: null,
  };
  entry.editorState = state;
  entry.mode = mode;
  touchEntry(draftKey, entry);
  evictOverflowEntries();
}

export function restoreComposerDraftEditorState(input: {
  readonly draftKey: string;
  readonly mode: ComposerEditorMode;
  readonly expectedValue: string;
  readonly serialize: (state: EditorState) => string;
  readonly targetSchema: EditorState["schema"];
  readonly targetPlugins: EditorState["plugins"];
}): EditorState | null {
  const entry = draftHistoryByKey.get(input.draftKey);
  if (!entry?.editorState) {
    entry?.retained?.clear();
    return null;
  }
  const savedState = entry.editorState;
  const matches =
    entry.mode === input.mode &&
    savedState.schema === input.targetSchema &&
    input.serialize(savedState) === input.expectedValue;
  if (!matches) {
    entry.editorState = null;
    entry.mode = null;
    entry.retained?.clear();
    return null;
  }
  touchEntry(input.draftKey, entry);
  return savedState.reconfigure({ plugins: input.targetPlugins });
}

export function clearComposerDraftHistory(draftKey: string): void {
  deleteEntry(draftKey);
}

export function forgetComposerDraftEditorState(draftKey: string): void {
  const entry = draftHistoryByKey.get(draftKey);
  if (!entry) return;
  entry.editorState = null;
  entry.mode = null;
}

export function clearComposerDraftHistoryWhere(matches: (draftKey: string) => boolean): void {
  for (const key of draftHistoryByKey.keys()) {
    if (matches(key)) deleteEntry(key);
  }
}
