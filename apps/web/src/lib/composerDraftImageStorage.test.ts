import { describe, expect, it } from "vite-plus/test";

import {
  COMPOSER_DRAFT_IMAGE_KEY_PREFIX,
  createComposerDraftImageStorage,
} from "./composerDraftImageStorage";
import type { StateStorage } from "./storage";

const MANIFEST_KEY = "coop:composer-drafts:v1";
const BASE_TIME_MS = 1_760_000_000_000;

interface TestDraftState {
  readonly draftsByThreadKey: Record<
    string,
    {
      readonly prompt: string;
      readonly attachments: ReadonlyArray<{ readonly id: string; readonly dataUrl: string }>;
    }
  >;
}

interface QuotaStorageController {
  readonly storage: Omit<StateStorage, "getItem"> & {
    readonly length: number;
    readonly key: (index: number) => string | null;
    readonly getItem: (key: string) => string | null;
  };
  readonly entries: Map<string, string>;
  readonly ops: Array<{
    readonly op: "set" | "remove";
    readonly key: string;
    readonly manifestHasMissingRef?: boolean;
  }>;
  setQuotaChars: (limit: number | null) => void;
  setErrorHook: (hook: ((key: string, value: string) => Error | null) | null) => void;
  totalChars: () => number;
}

function createQuotaTrackedStorage(
  initialQuotaChars: number | null = null,
): QuotaStorageController {
  const entries = new Map<string, string>();
  const ops: QuotaStorageController["ops"] = [];
  let quotaChars = initialQuotaChars;
  let errorHook: ((key: string, value: string) => Error | null) | null = null;

  const totalChars = () => {
    let total = 0;
    for (const [k, v] of entries) total += k.length + v.length;
    return total;
  };

  const storage = {
    get length() {
      return entries.size;
    },
    key(index: number) {
      return Array.from(entries.keys())[index] ?? null;
    },
    getItem(key: string) {
      return entries.get(key) ?? null;
    },
    setItem(key: string, value: string) {
      const injected = errorHook?.(key, value);
      if (injected) throw injected;
      if (quotaChars !== null) {
        const previousSize = entries.has(key) ? key.length + (entries.get(key)?.length ?? 0) : 0;
        const nextTotal = totalChars() - previousSize + key.length + value.length;
        if (nextTotal > quotaChars) {
          throw new DOMException("The quota has been exceeded.", "QuotaExceededError");
        }
      }
      entries.set(key, value);
      let manifestHasMissingRef: boolean | undefined;
      if (key === MANIFEST_KEY) {
        const parsed = JSON.parse(value) as { state?: TestDraftState };
        manifestHasMissingRef = false;
        for (const draft of Object.values(parsed.state?.draftsByThreadKey ?? {})) {
          for (const attachment of draft.attachments) {
            if (
              attachment.dataUrl.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX) &&
              !entries.has(attachment.dataUrl)
            ) {
              manifestHasMissingRef = true;
            }
          }
        }
      }
      ops.push(
        manifestHasMissingRef === undefined
          ? { op: "set", key }
          : { op: "set", key, manifestHasMissingRef },
      );
    },
    removeItem(key: string) {
      entries.delete(key);
      ops.push({ op: "remove", key });
    },
  };

  return {
    storage,
    entries,
    ops,
    setQuotaChars: (limit) => {
      quotaChars = limit;
    },
    setErrorHook: (hook) => {
      errorHook = hook;
    },
    totalChars,
  };
}

function serializeState(state: TestDraftState): string {
  return JSON.stringify({ version: 9, state });
}

function makeDataUrl(tag: string, payloadChars: number): string {
  return `data:image/png;base64,${tag}:${"A".repeat(payloadChars)}`;
}

describe("createComposerDraftImageStorage", () => {
  it("writes images before manifest and removes obsolete images only after manifest succeeds", () => {
    const tracked = createQuotaTrackedStorage();
    let clock = BASE_TIME_MS;
    const images = createComposerDraftImageStorage(tracked.storage, { now: () => clock });

    const first = images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: { prompt: "first", attachments: [{ id: "img-1", dataUrl: makeDataUrl("1", 40) }] },
        },
      },
      serializeManifest: serializeState,
    });
    expect(first.committed).toBe(true);
    expect(tracked.ops.map((entry) => entry.op)).toEqual(["set", "set"]);
    expect(tracked.ops[0]?.key.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX)).toBe(true);
    expect(tracked.ops[1]?.key).toBe(MANIFEST_KEY);
    expect(tracked.ops[1]?.manifestHasMissingRef).toBe(false);

    const oldKey = tracked.ops[0]?.key;
    tracked.ops.length = 0;
    clock += 1_000;

    const second = images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: { prompt: "second", attachments: [{ id: "img-2", dataUrl: makeDataUrl("2", 40) }] },
        },
      },
      serializeManifest: serializeState,
    });
    expect(second.committed).toBe(true);
    expect(tracked.ops).toHaveLength(3);
    expect(tracked.ops[0]?.op).toBe("set");
    expect(tracked.ops[0]?.key.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX)).toBe(true);
    expect(tracked.ops[1]?.op).toBe("set");
    expect(tracked.ops[1]?.key).toBe(MANIFEST_KEY);
    expect(tracked.ops[1]?.manifestHasMissingRef).toBe(false);
    expect(tracked.ops[2]).toEqual({ op: "remove", key: oldKey });
  });

  it("falls back on quota exhaustion without losing existing images or prompt updates", () => {
    const tracked = createQuotaTrackedStorage(2_000);
    const images = createComposerDraftImageStorage(tracked.storage, { now: () => BASE_TIME_MS });
    const imgSmall = makeDataUrl("small", 200);
    const imgHuge = makeDataUrl("huge", 2_500);

    const initial = images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: { prompt: "old", attachments: [{ id: "small", dataUrl: imgSmall }] },
        },
      },
      serializeManifest: serializeState,
    });
    expect(initial.committed).toBe(true);

    const next = images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: {
            prompt: "updated text",
            attachments: [
              { id: "small", dataUrl: imgSmall },
              { id: "huge", dataUrl: imgHuge },
            ],
          },
        },
      },
      serializeManifest: serializeState,
    });
    expect(next.committed).toBe(true);
    expect(next.quotaFallbackUsed).toBe(true);
    expect(next.droppedImageKeys.size).toBe(1);

    const restored = JSON.parse(tracked.entries.get(MANIFEST_KEY) as string) as {
      state: TestDraftState;
    };
    images.restore(restored);
    expect(restored.state.draftsByThreadKey.t1?.prompt).toBe("updated text");
    expect(restored.state.draftsByThreadKey.t1?.attachments).toEqual([
      { id: "small", dataUrl: imgSmall },
    ]);
    expect(
      Array.from(tracked.entries.keys()).filter((k) =>
        k.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX),
      ),
    ).toHaveLength(1);
  });

  it("rolls back newly written images when manifest write hits quota", () => {
    const tracked = createQuotaTrackedStorage();
    const images = createComposerDraftImageStorage(tracked.storage, { now: () => BASE_TIME_MS });
    const imgOld = makeDataUrl("old", 120);
    const imgNew = makeDataUrl("new", 400);

    images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: { prompt: "v1", attachments: [{ id: "old", dataUrl: imgOld }] },
        },
      },
      serializeManifest: serializeState,
    });

    const baselineSize = tracked.totalChars();
    // Allow imgNew to land, then reject the larger manifest that references both images.
    tracked.setQuotaChars(
      baselineSize + COMPOSER_DRAFT_IMAGE_KEY_PREFIX.length + 50 + imgNew.length + 10,
    );

    const result = images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: {
            prompt: "v2-prompt-update",
            attachments: [
              { id: "old", dataUrl: imgOld },
              { id: "new", dataUrl: imgNew },
            ],
          },
        },
      },
      serializeManifest: serializeState,
    });
    expect(result.committed).toBe(true);
    expect(result.quotaFallbackUsed).toBe(true);
    expect(result.droppedImageKeys.size).toBe(1);

    const parsed = JSON.parse(tracked.entries.get(MANIFEST_KEY) as string) as {
      state: TestDraftState;
    };
    images.restore(parsed);
    expect(parsed.state.draftsByThreadKey.t1?.prompt).toBe("v2-prompt-update");
    expect(parsed.state.draftsByThreadKey.t1?.attachments).toEqual([
      { id: "old", dataUrl: imgOld },
    ]);
    expect(
      Array.from(tracked.entries.keys()).filter((k) =>
        k.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX),
      ),
    ).toHaveLength(1);
  });
});

describe("createComposerDraftImageStorage recovery and safety guards", () => {
  it("replaces a large image under tight quota via two-phase commit without dangling refs", () => {
    const tracked = createQuotaTrackedStorage();
    const images = createComposerDraftImageStorage(tracked.storage, { now: () => BASE_TIME_MS });
    const imgOld = makeDataUrl("old", 900);
    const imgNew = makeDataUrl("new", 900);

    const first = images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: { prompt: "replace", attachments: [{ id: "old", dataUrl: imgOld }] },
        },
      },
      serializeManifest: serializeState,
    });
    expect(first.committed).toBe(true);

    // Room for only ONE 900-char image plus manifest, never both simultaneously.
    tracked.setQuotaChars(tracked.totalChars() + 200);
    tracked.ops.length = 0;

    const replaced = images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: { prompt: "replace", attachments: [{ id: "new", dataUrl: imgNew }] },
        },
      },
      serializeManifest: serializeState,
    });
    expect(replaced.committed).toBe(true);
    expect(replaced.droppedImageKeys.size).toBe(0);
    const manifestWrites = tracked.ops.filter(
      (entry) => entry.op === "set" && entry.key === MANIFEST_KEY,
    );
    expect(manifestWrites).toHaveLength(2);
    expect(manifestWrites.map((entry) => entry.manifestHasMissingRef)).toEqual([false, false]);

    const parsed = JSON.parse(tracked.entries.get(MANIFEST_KEY) as string) as {
      state: TestDraftState;
    };
    images.restore(parsed);
    expect(parsed.state.draftsByThreadKey.t1?.attachments).toEqual([
      { id: "new", dataUrl: imgNew },
    ]);
  });

  it("keeps legacy inline images inline when externalization exceeds quota", () => {
    const tracked = createQuotaTrackedStorage();
    const legacyImg = makeDataUrl("legacy", 1_000);
    tracked.entries.set(
      MANIFEST_KEY,
      serializeState({
        draftsByThreadKey: {
          t1: { prompt: "before", attachments: [{ id: "legacy", dataUrl: legacyImg }] },
        },
      }),
    );
    tracked.setQuotaChars(tracked.totalChars() + 120);

    const images = createComposerDraftImageStorage(tracked.storage, { now: () => BASE_TIME_MS });
    const result = images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: { prompt: "after", attachments: [{ id: "legacy", dataUrl: legacyImg }] },
        },
      },
      serializeManifest: serializeState,
    });
    expect(result.committed).toBe(true);
    expect(result.droppedImageKeys.size).toBe(0);

    const parsed = JSON.parse(tracked.entries.get(MANIFEST_KEY) as string) as {
      state: TestDraftState;
    };
    expect(parsed.state.draftsByThreadKey.t1?.prompt).toBe("after");
    expect(parsed.state.draftsByThreadKey.t1?.attachments).toEqual([
      { id: "legacy", dataUrl: legacyImg },
    ]);
  });

  it("rolls back staged images on CAS conflict and preserves concurrent writer state", () => {
    const tracked = createQuotaTrackedStorage();
    const tabA = createComposerDraftImageStorage(tracked.storage, { now: () => BASE_TIME_MS });
    const tabB = createComposerDraftImageStorage(tracked.storage, { now: () => BASE_TIME_MS + 10 });

    const initialRaw = tracked.storage.getItem(MANIFEST_KEY);
    // Tab B commits before Tab A writes its manifest.
    const commitB = tabB.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          tb: { prompt: "from B", attachments: [{ id: "b1", dataUrl: makeDataUrl("b", 60) }] },
        },
      },
      serializeManifest: serializeState,
      expectedPreviousRaw: initialRaw,
    });
    expect(commitB.committed).toBe(true);

    const commitA = tabA.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          ta: { prompt: "from A", attachments: [{ id: "a1", dataUrl: makeDataUrl("a", 60) }] },
        },
      },
      serializeManifest: serializeState,
      expectedPreviousRaw: initialRaw,
    });
    expect(commitA.committed).toBe(false);
    expect(commitA.conflict).toBe(true);
    expect(
      Array.from(tracked.entries.keys()).filter((k) =>
        k.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX),
      ),
    ).toHaveLength(1);
  });

  it("protects fresh in-flight keys and corrupt manifests during removeUnused, and clears manifest before images", () => {
    const tracked = createQuotaTrackedStorage();
    let clock = BASE_TIME_MS;
    const images = createComposerDraftImageStorage(tracked.storage, {
      now: () => clock,
      orphanGraceMs: 30_000,
    });

    const liveImg = makeDataUrl("live", 50);
    images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: { prompt: "live", attachments: [{ id: "live", dataUrl: liveImg }] },
        },
      },
      serializeManifest: serializeState,
    });

    const expiredKey = `${COMPOSER_DRAFT_IMAGE_KEY_PREFIX}${(clock - 60_000).toString(36)}-00000000-0000-4000-8000-000000000001`;
    const freshKey = `${COMPOSER_DRAFT_IMAGE_KEY_PREFIX}${(clock - 1_000).toString(36)}-00000000-0000-4000-8000-000000000002`;
    tracked.entries.set(expiredKey, makeDataUrl("expired", 40));
    tracked.entries.set(freshKey, makeDataUrl("fresh", 40));

    expect(images.removeUnused(MANIFEST_KEY)).toBe(1);
    expect(tracked.entries.has(expiredKey)).toBe(false);
    expect(tracked.entries.has(freshKey)).toBe(true);

    // Corrupt manifest must never trigger deletion of any image key.
    const savedManifest = tracked.entries.get(MANIFEST_KEY) as string;
    tracked.entries.set(MANIFEST_KEY, "{broken-json");
    clock += 120_000;
    expect(images.removeUnused(MANIFEST_KEY)).toBe(0);
    expect(tracked.entries.has(freshKey)).toBe(true);

    tracked.entries.set(MANIFEST_KEY, savedManifest);
    tracked.ops.length = 0;
    images.clear(MANIFEST_KEY);
    expect(tracked.ops[0]).toEqual({ op: "remove", key: MANIFEST_KEY });
  });
});

describe("createComposerDraftImageStorage error rollback and orphan reclaim", () => {
  it("rolls back newly written images on non-quota error without touching previous manifest or images", () => {
    const tracked = createQuotaTrackedStorage();
    const images = createComposerDraftImageStorage(tracked.storage, { now: () => BASE_TIME_MS });
    const imgKeep = makeDataUrl("keep", 50);
    const imgFirstNew = makeDataUrl("new1", 50);
    const imgFailing = makeDataUrl("new2", 50);

    images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: { prompt: "before", attachments: [{ id: "keep", dataUrl: imgKeep }] },
        },
      },
      serializeManifest: serializeState,
    });
    const manifestBefore = tracked.entries.get(MANIFEST_KEY);

    tracked.setErrorHook((key, value) =>
      key.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX) && value === imgFailing
        ? new DOMException("blocked", "SecurityError")
        : null,
    );

    expect(() =>
      images.writeAtomic<TestDraftState>({
        manifestKey: MANIFEST_KEY,
        state: {
          draftsByThreadKey: {
            t1: {
              prompt: "after",
              attachments: [
                { id: "keep", dataUrl: imgKeep },
                { id: "new1", dataUrl: imgFirstNew },
                { id: "new2", dataUrl: imgFailing },
              ],
            },
          },
        },
        serializeManifest: serializeState,
      }),
    ).toThrow("blocked");

    expect(tracked.entries.get(MANIFEST_KEY)).toBe(manifestBefore);
    const remainingImageKeys = Array.from(tracked.entries.keys()).filter((k) =>
      k.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX),
    );
    expect(remainingImageKeys).toHaveLength(1);
    expect(tracked.entries.get(remainingImageKeys[0] as string)).toBe(imgKeep);
  });

  it("reclaims expired orphan keys under quota pressure so new images fit without deleting live ones", () => {
    const tracked = createQuotaTrackedStorage();
    const images = createComposerDraftImageStorage(tracked.storage, {
      now: () => BASE_TIME_MS,
      orphanGraceMs: 30_000,
    });
    const imgLive = makeDataUrl("live", 100);
    const imgNew = makeDataUrl("new", 400);

    images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: { prompt: "live", attachments: [{ id: "live", dataUrl: imgLive }] },
        },
      },
      serializeManifest: serializeState,
    });

    const expiredOrphanKey = `${COMPOSER_DRAFT_IMAGE_KEY_PREFIX}${(BASE_TIME_MS - 120_000).toString(36)}-00000000-0000-4000-8000-000000000099`;
    tracked.entries.set(expiredOrphanKey, makeDataUrl("orphan", 600));
    // Leave just enough room if the expired orphan is reclaimed, not otherwise.
    tracked.setQuotaChars(tracked.totalChars() + 100);

    const result = images.writeAtomic<TestDraftState>({
      manifestKey: MANIFEST_KEY,
      state: {
        draftsByThreadKey: {
          t1: {
            prompt: "live+new",
            attachments: [
              { id: "live", dataUrl: imgLive },
              { id: "new", dataUrl: imgNew },
            ],
          },
        },
      },
      serializeManifest: serializeState,
    });
    expect(result.committed).toBe(true);
    expect(result.droppedImageKeys.size).toBe(0);
    expect(tracked.entries.has(expiredOrphanKey)).toBe(false);

    const parsed = JSON.parse(tracked.entries.get(MANIFEST_KEY) as string) as {
      state: TestDraftState;
    };
    images.restore(parsed);
    expect(parsed.state.draftsByThreadKey.t1?.attachments).toEqual([
      { id: "live", dataUrl: imgLive },
      { id: "new", dataUrl: imgNew },
    ]);
  });
});
