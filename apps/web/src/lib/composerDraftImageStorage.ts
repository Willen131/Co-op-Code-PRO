import { isQuotaExceededError, type StateStorage } from "./storage";

export const COMPOSER_DRAFT_IMAGE_KEY_PREFIX = "coop:composer-draft-image:v1:";
const COMPOSER_DRAFT_IMAGE_ORPHAN_GRACE_MS = 30_000;

function generateImageUuid(): string {
  const bytes = globalThis.crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = ((bytes[6] ?? 0) & 0x0f) | 0x40;
  bytes[8] = ((bytes[8] ?? 0) & 0x3f) | 0x80;
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

const TIMESTAMPED_IMAGE_KEY_SUFFIX_RE =
  /^([0-9a-z]+)-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

interface DraftWithImages {
  readonly attachments: ReadonlyArray<{ readonly dataUrl: string }>;
}

interface DraftsWithImages {
  readonly draftsByThreadKey: Readonly<Record<string, DraftWithImages>>;
}

interface AtomicDraftWriteInput<S extends DraftsWithImages> {
  readonly manifestKey: string;
  readonly state: S;
  readonly serializeManifest: (stateWithRefs: S) => string;
  readonly expectedPreviousRaw?: string | null;
}

interface AtomicDraftWriteResult<S extends DraftsWithImages> {
  readonly committed: boolean;
  readonly conflict: boolean;
  readonly manifestText: string | null;
  readonly persistedState: S | null;
  readonly droppedImageKeys: ReadonlySet<string>;
  readonly quotaFallbackUsed: boolean;
}

interface ComposerDraftImageStorageOptions {
  readonly now?: () => number;
  readonly orphanGraceMs?: number;
}

type ImagesByKey = ReadonlyMap<string, string>;

interface LiveManifestInfo {
  readonly status: "empty" | "ok" | "corrupt";
  readonly raw: string | null;
  readonly referencedKeys: ReadonlySet<string>;
  readonly inlineDataUrls: ReadonlySet<string>;
}

function isDraftQuotaError(error: unknown): boolean {
  if (isQuotaExceededError(error)) return true;
  return (
    error instanceof Error && /QuotaExceededError|NS_ERROR_DOM_QUOTA_REACHED/i.test(error.message)
  );
}

function readItemSafe(storage: StateStorage, key: string): string | null {
  try {
    const value = storage.getItem(key);
    return typeof value === "string" ? value : null;
  } catch {
    return null;
  }
}

function removeItemSafe(storage: StateStorage, key: string): boolean {
  try {
    storage.removeItem(key);
    return true;
  } catch {
    return false;
  }
}

function listImageKeys(storage: StateStorage): string[] {
  const candidate = storage as StateStorage & {
    readonly length?: unknown;
    readonly key?: unknown;
  };
  if (typeof candidate.length === "number" && typeof candidate.key === "function") {
    const keys: string[] = [];
    for (let index = 0; index < candidate.length; index += 1) {
      const key = (candidate.key as (idx: number) => string | null)(index);
      if (typeof key === "string" && key.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX)) {
        keys.push(key);
      }
    }
    return keys;
  }
  return Object.keys(storage).filter((key) => key.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX));
}

function parseImageKeyCreatedAt(key: string): number | null {
  if (!key.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX)) return null;
  const suffix = key.slice(COMPOSER_DRAFT_IMAGE_KEY_PREFIX.length);
  const match = TIMESTAMPED_IMAGE_KEY_SUFFIX_RE.exec(suffix);
  if (!match?.[1]) return null;
  const parsed = Number.parseInt(match[1], 36);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
}

function readLiveManifest(storage: StateStorage, manifestKey: string): LiveManifestInfo {
  const raw = readItemSafe(storage, manifestKey);
  if (raw === null || raw.length === 0) {
    return { status: "empty", raw, referencedKeys: new Set(), inlineDataUrls: new Set() };
  }
  let parsed: { state?: Partial<DraftsWithImages> | null } | null = null;
  try {
    parsed = JSON.parse(raw) as { state?: Partial<DraftsWithImages> | null } | null;
  } catch {
    return { status: "corrupt", raw, referencedKeys: new Set(), inlineDataUrls: new Set() };
  }
  const referencedKeys = new Set<string>();
  const inlineDataUrls = new Set<string>();
  for (const draft of Object.values(parsed?.state?.draftsByThreadKey ?? {})) {
    if (!Array.isArray(draft?.attachments)) continue;
    for (const attachment of draft.attachments) {
      const dataUrl = attachment?.dataUrl;
      if (typeof dataUrl !== "string") continue;
      if (dataUrl.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX)) referencedKeys.add(dataUrl);
      else inlineDataUrls.add(dataUrl);
    }
  }
  return { status: "ok", raw, referencedKeys, inlineDataUrls };
}

function applyManifestAttachmentPolicy<S extends DraftsWithImages>(
  stateWithRefs: S,
  images: ImagesByKey,
  droppedKeys: ReadonlySet<string>,
  inlineFallbackKeys: ReadonlySet<string>,
): {
  readonly manifestState: S;
  readonly persistedLogicalState: S;
  readonly keptImages: Map<string, string>;
} {
  const keptImages = new Map<string, string>();
  const manifestDrafts: Record<string, DraftWithImages> = {};
  const logicalDrafts: Record<string, DraftWithImages> = {};

  for (const [threadKey, draft] of Object.entries(stateWithRefs.draftsByThreadKey)) {
    if (!draft.attachments?.length) {
      manifestDrafts[threadKey] = draft;
      logicalDrafts[threadKey] = draft;
      continue;
    }
    const manifestAttachments: Array<{ readonly dataUrl: string }> = [];
    const logicalAttachments: Array<{ readonly dataUrl: string }> = [];
    for (const attachment of draft.attachments) {
      const key = attachment.dataUrl;
      if (droppedKeys.has(key)) continue;
      const originalDataUrl = images.get(key) ?? key;
      if (inlineFallbackKeys.has(key)) {
        const inlineAttachment = { ...attachment, dataUrl: originalDataUrl };
        manifestAttachments.push(inlineAttachment);
        logicalAttachments.push(inlineAttachment);
      } else {
        manifestAttachments.push(attachment);
        logicalAttachments.push({ ...attachment, dataUrl: originalDataUrl });
        keptImages.set(key, originalDataUrl);
      }
    }
    manifestDrafts[threadKey] = { ...draft, attachments: manifestAttachments };
    logicalDrafts[threadKey] = { ...draft, attachments: logicalAttachments };
  }

  return {
    manifestState: { ...stateWithRefs, draftsByThreadKey: manifestDrafts },
    persistedLogicalState: { ...stateWithRefs, draftsByThreadKey: logicalDrafts },
    keptImages,
  };
}

function pickLargestKey(keys: ReadonlySet<string>, images: ImagesByKey): string | null {
  let largestKey: string | null = null;
  let largestSize = -1;
  for (const key of keys) {
    const size = images.get(key)?.length ?? 0;
    if (size > largestSize) {
      largestSize = size;
      largestKey = key;
    }
  }
  return largestKey;
}

function rollbackKeys(storage: StateStorage, keys: Iterable<string>): void {
  for (const key of keys) {
    removeItemSafe(storage, key);
  }
}

interface ManifestCommitOutcome<S extends DraftsWithImages> {
  readonly committed: boolean;
  readonly manifestText: string | null;
  readonly persistedLogicalState: S | null;
  readonly keptImages: Map<string, string>;
  readonly quotaFallbackUsed: boolean;
}

function commitManifestWithQuotaRollback<S extends DraftsWithImages>(input: {
  readonly storage: StateStorage;
  readonly manifestKey: string;
  readonly extractedState: S;
  readonly images: ImagesByKey;
  readonly serializeManifest: (stateWithRefs: S) => string;
  readonly writtenNewKeys: Set<string>;
  readonly droppedKeys: Set<string>;
  readonly inlineFallbackKeys: Set<string>;
  readonly previousInlineDataUrls: ReadonlySet<string>;
  readonly reclaimOrphans: (protectedKeys: ReadonlySet<string>) => number;
}): ManifestCommitOutcome<S> {
  let quotaFallbackUsed = input.droppedKeys.size > 0 || input.inlineFallbackKeys.size > 0;
  let triedOrphanReclaim = false;

  while (true) {
    const applied = applyManifestAttachmentPolicy(
      input.extractedState,
      input.images,
      input.droppedKeys,
      input.inlineFallbackKeys,
    );
    const manifestText = input.serializeManifest(applied.manifestState);
    try {
      input.storage.setItem(input.manifestKey, manifestText);
      return {
        committed: true,
        manifestText,
        persistedLogicalState: applied.persistedLogicalState,
        keptImages: applied.keptImages,
        quotaFallbackUsed,
      };
    } catch (error) {
      if (!isDraftQuotaError(error)) {
        rollbackKeys(input.storage, input.writtenNewKeys);
        input.writtenNewKeys.clear();
        throw error;
      }
      quotaFallbackUsed = true;
      if (!triedOrphanReclaim) {
        triedOrphanReclaim = true;
        if (input.reclaimOrphans(input.writtenNewKeys) > 0) continue;
      }
      const victim = pickLargestKey(input.writtenNewKeys, input.images);
      if (victim === null) {
        return {
          committed: false,
          manifestText: null,
          persistedLogicalState: null,
          keptImages: new Map(),
          quotaFallbackUsed: true,
        };
      }
      removeItemSafe(input.storage, victim);
      input.writtenNewKeys.delete(victim);
      const originalDataUrl = input.images.get(victim);
      if (originalDataUrl !== undefined && input.previousInlineDataUrls.has(originalDataUrl)) {
        input.inlineFallbackKeys.add(victim);
      } else {
        input.droppedKeys.add(victim);
      }
    }
  }
}

function reclaimExpiredOrphans(input: {
  readonly storage: StateStorage;
  readonly liveReferencedKeys: ReadonlySet<string>;
  readonly protectedKeys: ReadonlySet<string>;
  readonly nowMs: number;
  readonly orphanGraceMs: number;
  readonly ignoreGraceWindow: boolean;
}): number {
  let removed = 0;
  for (const key of listImageKeys(input.storage)) {
    if (input.liveReferencedKeys.has(key) || input.protectedKeys.has(key)) continue;
    if (!input.ignoreGraceWindow) {
      const createdAt = parseImageKeyCreatedAt(key);
      if (createdAt !== null && input.nowMs - createdAt < input.orphanGraceMs) continue;
    }
    if (removeItemSafe(input.storage, key)) removed += 1;
  }
  return removed;
}

function writeImageEntriesFirst(input: {
  readonly storage: StateStorage;
  readonly targetKeys: Iterable<string>;
  readonly images: ImagesByKey;
  readonly writtenNewKeys: Set<string>;
  readonly reclaimOrphans: (protectedKeys: ReadonlySet<string>) => number;
}): Set<string> {
  const failedQuotaKeys = new Set<string>();
  for (const key of input.targetKeys) {
    const dataUrl = input.images.get(key);
    if (dataUrl === undefined || readItemSafe(input.storage, key) === dataUrl) continue;
    try {
      input.storage.setItem(key, dataUrl);
      input.writtenNewKeys.add(key);
    } catch (error) {
      if (!isDraftQuotaError(error)) {
        rollbackKeys(input.storage, input.writtenNewKeys);
        input.writtenNewKeys.clear();
        throw error;
      }
      const protectedKeys = new Set<string>([...input.writtenNewKeys, ...input.images.keys()]);
      if (input.reclaimOrphans(protectedKeys) > 0) {
        try {
          input.storage.setItem(key, dataUrl);
          input.writtenNewKeys.add(key);
          continue;
        } catch (retryError) {
          if (!isDraftQuotaError(retryError)) {
            rollbackKeys(input.storage, input.writtenNewKeys);
            input.writtenNewKeys.clear();
            throw retryError;
          }
        }
      }
      failedQuotaKeys.add(key);
    }
  }
  return failedQuotaKeys;
}

/**
 * Keeps each draft picture in its own storage entry written before the drafts
 * manifest, rolls back failed writes cleanly on quota errors, and prunes
 * obsolete images only after the live manifest no longer references them.
 */
export function createComposerDraftImageStorage(
  storage: StateStorage,
  options?: ComposerDraftImageStorageOptions,
) {
  const now = options?.now ?? (() => Date.now());
  const orphanGraceMs = options?.orphanGraceMs ?? COMPOSER_DRAFT_IMAGE_ORPHAN_GRACE_MS;
  let saved: ImagesByKey = new Map();

  const restore = (parsed: { state?: Partial<DraftsWithImages> | null } | null): void => {
    const images = new Map<string, string>();
    for (const draft of Object.values(parsed?.state?.draftsByThreadKey ?? {})) {
      if (!Array.isArray(draft?.attachments)) continue;
      const mutable = draft as { attachments: Array<{ dataUrl?: unknown } | null> };
      mutable.attachments = mutable.attachments.filter((attachment) => {
        const key = attachment?.dataUrl;
        if (
          !attachment ||
          typeof key !== "string" ||
          !key.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX)
        ) {
          return true;
        }
        const dataUrl = images.get(key) ?? readItemSafe(storage, key);
        if (typeof dataUrl !== "string") return false;
        images.set(key, dataUrl);
        attachment.dataUrl = dataUrl;
        return true;
      });
    }
    saved = images;
  };

  const extract = <S extends DraftsWithImages>(
    state: S,
    existingKeys?: ReadonlySet<string>,
  ): { state: S; images: ImagesByKey } => {
    const images = new Map<string, string>();
    const liveExisting = new Map<string, string>();
    if (existingKeys) {
      for (const key of existingKeys) {
        if (saved.has(key)) continue;
        const storedDataUrl = readItemSafe(storage, key);
        if (storedDataUrl !== null) liveExisting.set(key, storedDataUrl);
      }
    }
    const keyOf = (dataUrl: string) => {
      for (const entries of [images, saved, liveExisting]) {
        for (const [key, value] of entries) {
          if (value === dataUrl) return key;
        }
      }
      return `${COMPOSER_DRAFT_IMAGE_KEY_PREFIX}${now().toString(36)}-${generateImageUuid()}`;
    };
    const draftsByThreadKey = Object.fromEntries(
      Object.entries(state.draftsByThreadKey).map(([threadKey, draft]) => {
        if (!draft.attachments?.length) return [threadKey, draft];
        const attachments = draft.attachments.map((attachment) => {
          const key = keyOf(attachment.dataUrl);
          images.set(key, attachment.dataUrl);
          return { ...attachment, dataUrl: key };
        });
        return [threadKey, { ...draft, attachments }];
      }),
    );
    return { state: { ...state, draftsByThreadKey }, images };
  };

  const writeAtomic = <S extends DraftsWithImages>(
    input: AtomicDraftWriteInput<S>,
  ): AtomicDraftWriteResult<S> => {
    const before = readLiveManifest(storage, input.manifestKey);
    if (input.expectedPreviousRaw !== undefined && before.raw !== input.expectedPreviousRaw) {
      return {
        committed: false,
        conflict: true,
        manifestText: null,
        persistedState: null,
        droppedImageKeys: new Set(),
        quotaFallbackUsed: false,
      };
    }
    const { state: extractedState, images } = extract(input.state, before.referencedKeys);
    const writtenNewKeys = new Set<string>();
    const reclaimOrphans = (protectedKeys: ReadonlySet<string>): number =>
      before.status === "corrupt"
        ? 0
        : reclaimExpiredOrphans({
            storage,
            liveReferencedKeys: before.referencedKeys,
            protectedKeys,
            nowMs: now(),
            orphanGraceMs,
            ignoreGraceWindow: false,
          });
    const failedQuotaKeys = writeImageEntriesFirst({
      storage,
      targetKeys: images.keys(),
      images,
      writtenNewKeys,
      reclaimOrphans,
    });
    if (
      input.expectedPreviousRaw !== undefined &&
      readItemSafe(storage, input.manifestKey) !== input.expectedPreviousRaw
    ) {
      rollbackKeys(storage, writtenNewKeys);
      return {
        committed: false,
        conflict: true,
        manifestText: null,
        persistedState: null,
        droppedImageKeys: new Set(),
        quotaFallbackUsed: false,
      };
    }
    const inlineFallbackKeys = new Set<string>();
    const droppedKeys = new Set<string>();
    for (const key of failedQuotaKeys) {
      const dataUrl = images.get(key);
      if (dataUrl !== undefined && before.inlineDataUrls.has(dataUrl)) inlineFallbackKeys.add(key);
      else droppedKeys.add(key);
    }
    let outcome = commitManifestWithQuotaRollback({
      storage,
      manifestKey: input.manifestKey,
      extractedState,
      images,
      serializeManifest: input.serializeManifest,
      writtenNewKeys,
      droppedKeys,
      inlineFallbackKeys,
      previousInlineDataUrls: before.inlineDataUrls,
      reclaimOrphans,
    });
    if (!outcome.committed) {
      return {
        committed: false,
        conflict: false,
        manifestText: null,
        persistedState: null,
        droppedImageKeys: droppedKeys,
        quotaFallbackUsed: outcome.quotaFallbackUsed,
      };
    }
    let freedObsoleteCount = 0;
    if (readItemSafe(storage, input.manifestKey) === outcome.manifestText) {
      const previousKeys = new Set<string>([...saved.keys(), ...before.referencedKeys]);
      for (const key of previousKeys) {
        if (!outcome.keptImages.has(key) && removeItemSafe(storage, key)) freedObsoleteCount += 1;
      }
    }
    saved = outcome.keptImages;

    if (
      freedObsoleteCount > 0 &&
      droppedKeys.size > 0 &&
      readItemSafe(storage, input.manifestKey) === outcome.manifestText
    ) {
      const pass2WrittenKeys = new Set<string>();
      try {
        const pass2Failed = writeImageEntriesFirst({
          storage,
          targetKeys: droppedKeys,
          images,
          writtenNewKeys: pass2WrittenKeys,
          reclaimOrphans: () => 0,
        });
        if (pass2WrittenKeys.size > 0) {
          const nextDroppedKeys = new Set<string>(pass2Failed);
          const pass2Outcome = commitManifestWithQuotaRollback({
            storage,
            manifestKey: input.manifestKey,
            extractedState,
            images,
            serializeManifest: input.serializeManifest,
            writtenNewKeys: pass2WrittenKeys,
            droppedKeys: nextDroppedKeys,
            inlineFallbackKeys,
            previousInlineDataUrls: before.inlineDataUrls,
            reclaimOrphans: () => 0,
          });
          if (pass2Outcome.committed) {
            outcome = pass2Outcome;
            saved = pass2Outcome.keptImages;
            droppedKeys.clear();
            for (const key of nextDroppedKeys) droppedKeys.add(key);
          }
        }
      } catch {
        rollbackKeys(storage, pass2WrittenKeys);
      }
    }
    return {
      committed: true,
      conflict: false,
      manifestText: outcome.manifestText,
      persistedState: outcome.persistedLogicalState,
      droppedImageKeys: droppedKeys,
      quotaFallbackUsed: outcome.quotaFallbackUsed,
    };
  };

  const removeUnused = (
    manifestKey: string,
    removeOptions?: { readonly ignoreGraceWindow?: boolean },
  ): number => {
    const live = readLiveManifest(storage, manifestKey);
    if (live.status === "corrupt") return 0;
    return reclaimExpiredOrphans({
      storage,
      liveReferencedKeys: live.referencedKeys,
      protectedKeys: new Set(saved.keys()),
      nowMs: now(),
      orphanGraceMs,
      ignoreGraceWindow: removeOptions?.ignoreGraceWindow === true,
    });
  };

  const clear = (manifestKey: string): void => {
    const live = readLiveManifest(storage, manifestKey);
    storage.removeItem(manifestKey);
    if (readItemSafe(storage, manifestKey) === null) {
      const keysToClear = new Set<string>([...saved.keys(), ...live.referencedKeys]);
      for (const key of keysToClear) removeItemSafe(storage, key);
    }
    saved = new Map();
  };

  return { restore, extract, writeAtomic, removeUnused, clear };
}
