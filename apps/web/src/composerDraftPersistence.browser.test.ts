import { scopeThreadRef } from "@coop-code/client-runtime/environment";
import { EnvironmentId, ThreadId } from "@coop-code/contracts";
import { describe, expect, it, vi } from "vite-plus/test";

import {
  COMPOSER_DRAFT_STORAGE_KEY,
  type ComposerImageAttachment,
  type PersistedComposerImageAttachment,
  useComposerDraftStore,
} from "./composerDraftStore";
import { COMPOSER_DRAFT_STORAGE_LOCK_NAME } from "./lib/composerDraftCrossTabLock";
import {
  COMPOSER_DRAFT_IMAGE_KEY_PREFIX,
  createComposerDraftImageStorage,
} from "./lib/composerDraftImageStorage";

const ENV_ID = EnvironmentId.make("browser-draft-persistence-env");
const QUOTA_FILLER_KEY = "__coop_test_quota_filler__";

function makePngBytes(size: number, fillByte: number): Uint8Array<ArrayBuffer> {
  const bytes = new Uint8Array(new ArrayBuffer(size));
  bytes.fill(fillByte);
  return bytes;
}

function makeTestAttachment(
  id: string,
  payloadChars: number,
  fillChar: string,
): {
  readonly image: ComposerImageAttachment;
  readonly persisted: PersistedComposerImageAttachment;
} {
  const payload = fillChar.repeat(payloadChars);
  const dataUrl = `data:image/png;base64,${payload}`;
  const bytes = makePngBytes(Math.max(4, Math.min(256, payloadChars)), fillChar.charCodeAt(0));
  const file = new File([bytes], `${id}.png`, { type: "image/png" });
  return {
    image: {
      type: "image",
      id,
      name: file.name,
      mimeType: "image/png",
      sizeBytes: dataUrl.length,
      previewUrl: dataUrl,
      file,
    },
    persisted: {
      id,
      name: file.name,
      mimeType: "image/png",
      sizeBytes: dataUrl.length,
      dataUrl,
    },
  };
}

function listRealDraftImageKeys(): string[] {
  const keys: string[] = [];
  for (let index = 0; index < window.localStorage.length; index += 1) {
    const key = window.localStorage.key(index);
    if (key?.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX)) {
      keys.push(key);
    }
  }
  return keys;
}

function readRealManifest(): {
  readonly version: number;
  readonly state: {
    readonly draftsByThreadKey: Record<
      string,
      {
        readonly prompt: string;
        readonly attachments: ReadonlyArray<{ readonly id: string; readonly dataUrl: string }>;
      }
    >;
  };
} | null {
  const raw = window.localStorage.getItem(COMPOSER_DRAFT_STORAGE_KEY);
  return typeof raw === "string" ? (JSON.parse(raw) as ReturnType<typeof readRealManifest>) : null;
}

function drainCrossTabLock(): Promise<void> {
  return navigator.locks.request(
    COMPOSER_DRAFT_STORAGE_LOCK_NAME,
    { mode: "exclusive" },
    () => undefined,
  );
}

/**
 * Binary-searches Chromium's real localStorage quota and reserves everything
 * except approximately `freeChars` characters using a single filler key.
 */
function fillRealLocalStorageLeaving(freeChars: number): number {
  window.localStorage.removeItem(QUOTA_FILLER_KEY);
  let low = 0;
  let high = 12_000_000;
  for (let step = 0; step < 24; step += 1) {
    const mid = Math.floor((low + high) / 2);
    let fits = false;
    try {
      window.localStorage.setItem(QUOTA_FILLER_KEY, "x".repeat(mid));
      fits = true;
    } catch {
      fits = false;
    }
    if (fits) low = mid + 1;
    else high = mid - 1;
  }
  const maxFit = Math.max(0, low - 1);
  const reserve = Math.max(0, maxFit - freeChars);
  window.localStorage.setItem(QUOTA_FILLER_KEY, "x".repeat(reserve));
  return maxFit;
}

async function resetBrowserDraftState(): Promise<void> {
  window.localStorage.removeItem(QUOTA_FILLER_KEY);
  await useComposerDraftStore.persist.clearStorage();
  for (const key of listRealDraftImageKeys()) {
    window.localStorage.removeItem(key);
  }
  window.localStorage.removeItem(COMPOSER_DRAFT_STORAGE_KEY);
  useComposerDraftStore.setState({
    draftsByThreadKey: {},
    draftThreadsByThreadKey: {},
    logicalProjectDraftThreadKeyByLogicalProjectKey: {},
    stickyModelSelectionByProvider: {},
    stickyOptionsByModelByProvider: {},
    stickyActiveProvider: null,
  });
  await drainCrossTabLock();
}

async function setupBrowserDraftEnv(): Promise<AsyncDisposable> {
  await resetBrowserDraftState();
  return {
    async [Symbol.asyncDispose]() {
      vi.restoreAllMocks();
      await resetBrowserDraftState();
    },
  };
}

describe("composer draft real-browser concurrency and atomic persistence", () => {
  it("serializes concurrent cross-tab writes via real navigator.locks without losing drafts or images", async () => {
    await using _env = await setupBrowserDraftEnv();
    const threadA = scopeThreadRef(ENV_ID, ThreadId.make("lock-thread-a"));
    const threadB = scopeThreadRef(ENV_ID, ThreadId.make("lock-thread-b"));
    const keyA = `${ENV_ID}:${threadA.threadId}`;
    const keyB = `${ENV_ID}:${threadB.threadId}`;
    const imgA = makeTestAttachment("img-a", 1_200, "A");
    const imgB = makeTestAttachment("img-b", 1_200, "B");

    const peerLockGate: { release: (() => void) | null } = { release: null };
    const peerAcquiredGate: { resolve: (() => void) | null } = { resolve: null };
    const peerLockAcquired = new Promise<void>((resolve) => {
      peerAcquiredGate.resolve = resolve;
    });
    const events: string[] = [];

    // Peer tab holds the real cross-tab Web Lock while writing its image and manifest.
    const peerWriter = navigator.locks.request(
      COMPOSER_DRAFT_STORAGE_LOCK_NAME,
      { mode: "exclusive" },
      async () => {
        events.push("peer:acquired");
        peerAcquiredGate.resolve?.();
        await new Promise<void>((resolve) => {
          peerLockGate.release = resolve;
        });
        const peerImages = createComposerDraftImageStorage(window.localStorage);
        const committed = peerImages.writeAtomic({
          manifestKey: COMPOSER_DRAFT_STORAGE_KEY,
          state: {
            draftsByThreadKey: {
              [keyA]: {
                prompt: "draft from peer tab",
                attachments: [imgA.persisted],
              },
            },
            draftThreadsByThreadKey: {},
            logicalProjectDraftThreadKeyByLogicalProjectKey: {},
          },
          serializeManifest: (stateWithRefs) =>
            JSON.stringify({ version: 9, state: stateWithRefs }),
        });
        expect(committed.committed).toBe(true);
        events.push("peer:committed");
      },
    );

    await peerLockAcquired;

    const store = useComposerDraftStore.getState();
    store.setPrompt(threadB, "draft from active tab");
    store.addImage(threadB, imgB.image);
    const activeWrite = store.syncPersistedAttachments(threadB, [imgB.persisted]).then(() => {
      events.push("active:committed");
    });

    // Active tab must wait while peer holds the real exclusive Web Lock.
    await Promise.resolve();
    expect(events).toEqual(["peer:acquired"]);

    peerLockGate.release?.();
    await Promise.all([peerWriter, activeWrite]);

    expect(events).toEqual(["peer:acquired", "peer:committed", "active:committed"]);
    const manifest = readRealManifest();
    expect(manifest?.state.draftsByThreadKey[keyA]?.prompt).toBe("draft from peer tab");
    expect(manifest?.state.draftsByThreadKey[keyB]?.prompt).toBe("draft from active tab");
    const refA = manifest?.state.draftsByThreadKey[keyA]?.attachments[0]?.dataUrl ?? "";
    const refB = manifest?.state.draftsByThreadKey[keyB]?.attachments[0]?.dataUrl ?? "";
    expect(refA.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX)).toBe(true);
    expect(refB.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX)).toBe(true);
    expect(window.localStorage.getItem(refA)).toBe(imgA.persisted.dataUrl);
    expect(window.localStorage.getItem(refB)).toBe(imgB.persisted.dataUrl);
    expect(
      useComposerDraftStore.getState().getComposerDraft(threadB)?.nonPersistedImageIds,
    ).toEqual([]);
  });

  it("coordinates writes across a real same-origin iframe sharing localStorage and Web Locks", async () => {
    await using _env = await setupBrowserDraftEnv();
    const iframe = document.createElement("iframe");
    iframe.src = "about:blank";
    document.body.append(iframe);
    using _cleanup = { [Symbol.dispose]: () => iframe.remove() };

    const iframeWindow = iframe.contentWindow;
    expect(iframeWindow).not.toBeNull();
    if (!iframeWindow) return;

    const threadMain = scopeThreadRef(ENV_ID, ThreadId.make("iframe-main"));
    const threadFrame = scopeThreadRef(ENV_ID, ThreadId.make("iframe-peer"));
    const keyMain = `${ENV_ID}:${threadMain.threadId}`;
    const keyFrame = `${ENV_ID}:${threadFrame.threadId}`;
    const imgMain = makeTestAttachment("main-shot", 800, "M");
    const imgFrame = makeTestAttachment("frame-shot", 800, "F");

    let resolveStorageEvent: ((key: string) => void) | null = null;
    const manifestStorageEvent = new Promise<string>((resolve) => {
      resolveStorageEvent = resolve;
    });
    const onStorage = (event: StorageEvent) => {
      if (event.key === COMPOSER_DRAFT_STORAGE_KEY) {
        resolveStorageEvent?.(event.key);
      }
    };
    window.addEventListener("storage", onStorage);
    using _listener = {
      [Symbol.dispose]: () => window.removeEventListener("storage", onStorage),
    };

    const iframeWrite = iframeWindow.navigator.locks.request(
      COMPOSER_DRAFT_STORAGE_LOCK_NAME,
      { mode: "exclusive" },
      () => {
        const frameStorage = createComposerDraftImageStorage(iframeWindow.localStorage);
        const raw = iframeWindow.localStorage.getItem(COMPOSER_DRAFT_STORAGE_KEY);
        const existing = raw
          ? (JSON.parse(raw) as {
              state: {
                draftsByThreadKey: Record<
                  string,
                  { prompt: string; attachments: Array<{ id: string; dataUrl: string }> }
                >;
                draftThreadsByThreadKey: Record<string, unknown>;
                logicalProjectDraftThreadKeyByLogicalProjectKey: Record<string, string>;
              };
            })
          : null;
        if (existing) frameStorage.restore(existing);
        const mergedState = {
          draftsByThreadKey: {
            ...existing?.state.draftsByThreadKey,
            [keyFrame]: { prompt: "from iframe", attachments: [imgFrame.persisted] },
          },
          draftThreadsByThreadKey: existing?.state.draftThreadsByThreadKey ?? {},
          logicalProjectDraftThreadKeyByLogicalProjectKey:
            existing?.state.logicalProjectDraftThreadKeyByLogicalProjectKey ?? {},
        };
        const result = frameStorage.writeAtomic({
          manifestKey: COMPOSER_DRAFT_STORAGE_KEY,
          state: mergedState,
          serializeManifest: (stateWithRefs) =>
            JSON.stringify({ version: 9, state: stateWithRefs }),
        });
        expect(result.committed).toBe(true);
      },
    );

    const store = useComposerDraftStore.getState();
    store.setPrompt(threadMain, "from parent window");
    store.addImage(threadMain, imgMain.image);
    const parentWrite = store.syncPersistedAttachments(threadMain, [imgMain.persisted]);

    const [observedStorageKey] = await Promise.all([
      manifestStorageEvent,
      iframeWrite,
      parentWrite,
    ]);

    const manifest = readRealManifest();
    expect(manifest?.state.draftsByThreadKey[keyMain]?.prompt).toBe("from parent window");
    expect(manifest?.state.draftsByThreadKey[keyFrame]?.prompt).toBe("from iframe");
    expect(listRealDraftImageKeys()).toHaveLength(2);
    expect(observedStorageKey).toBe(COMPOSER_DRAFT_STORAGE_KEY);
  });

  it("writes image entries before manifest and removes obsolete keys only after manifest commit", async () => {
    await using _env = await setupBrowserDraftEnv();
    const threadRef = scopeThreadRef(ENV_ID, ThreadId.make("order-thread"));
    const img1 = makeTestAttachment("order-1", 600, "1");
    const img2 = makeTestAttachment("order-2", 600, "2");
    const nativeSetItem = Storage.prototype.setItem;
    const nativeRemoveItem = Storage.prototype.removeItem;
    const trace: Array<{ readonly op: "set" | "remove"; readonly key: string }> = [];

    vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      key: string,
      value: string,
    ) {
      nativeSetItem.call(this, key, value);
      if (this === window.localStorage) {
        trace.push({ op: "set", key });
        if (key === COMPOSER_DRAFT_STORAGE_KEY) {
          const parsed = JSON.parse(value) as {
            state: {
              draftsByThreadKey: Record<
                string,
                { attachments: ReadonlyArray<{ dataUrl: string }> }
              >;
            };
          };
          for (const draft of Object.values(parsed.state.draftsByThreadKey)) {
            for (const attachment of draft.attachments) {
              if (attachment.dataUrl.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX)) {
                expect(window.localStorage.getItem(attachment.dataUrl)).not.toBeNull();
              }
            }
          }
        }
      }
    });
    vi.spyOn(Storage.prototype, "removeItem").mockImplementation(function (
      this: Storage,
      key: string,
    ) {
      nativeRemoveItem.call(this, key);
      if (this === window.localStorage) {
        trace.push({ op: "remove", key });
      }
    });

    const store = useComposerDraftStore.getState();
    store.setPrompt(threadRef, "step 1");
    store.addImage(threadRef, img1.image);
    await store.syncPersistedAttachments(threadRef, [img1.persisted]);

    const firstKey = listRealDraftImageKeys()[0];
    expect(firstKey).toBeDefined();
    trace.length = 0;

    store.removeImage(threadRef, img1.image.id);
    store.addImage(threadRef, img2.image);
    await store.syncPersistedAttachments(threadRef, [img2.persisted]);

    const manifestIndex = trace.findIndex(
      (entry) => entry.op === "set" && entry.key === COMPOSER_DRAFT_STORAGE_KEY,
    );
    const newImageIndex = trace.findIndex(
      (entry) => entry.op === "set" && entry.key.startsWith(COMPOSER_DRAFT_IMAGE_KEY_PREFIX),
    );
    const oldRemoveIndex = trace.findIndex(
      (entry) => entry.op === "remove" && entry.key === firstKey,
    );
    expect(newImageIndex).toBeGreaterThanOrEqual(0);
    expect(manifestIndex).toBeGreaterThan(newImageIndex);
    expect(oldRemoveIndex).toBeGreaterThan(manifestIndex);
  });
});

describe("composer draft real-browser quota fallback and safe orphan cleanup", () => {
  it("preserves existing images and prompt text on real Chromium QuotaExceededError and recovers once space frees", async () => {
    await using _env = await setupBrowserDraftEnv();
    const maxFit = fillRealLocalStorageLeaving(120_000);
    expect(maxFit).toBeGreaterThan(200_000);

    const threadRef = scopeThreadRef(ENV_ID, ThreadId.make("real-quota-thread"));
    const threadKey = `${ENV_ID}:${threadRef.threadId}`;
    const imgKeep = makeTestAttachment("keep-img", 35_000, "K");
    const imgOverflow = makeTestAttachment("overflow-img", 220_000, "O");

    const store = useComposerDraftStore.getState();
    store.setPrompt(threadRef, "initial prompt");
    store.addImage(threadRef, imgKeep.image);
    await store.syncPersistedAttachments(threadRef, [imgKeep.persisted]);

    expect(
      useComposerDraftStore.getState().getComposerDraft(threadRef)?.nonPersistedImageIds,
    ).toEqual([]);
    expect(listRealDraftImageKeys()).toHaveLength(1);
    const keepStorageKey = listRealDraftImageKeys()[0] as string;

    // Now add an image larger than the remaining real Chromium localStorage quota.
    store.setPrompt(threadRef, "updated prompt must survive quota failure");
    store.addImage(threadRef, imgOverflow.image);
    await store.syncPersistedAttachments(threadRef, [imgKeep.persisted, imgOverflow.persisted]);

    const afterQuota = useComposerDraftStore.getState().getComposerDraft(threadRef);
    expect(afterQuota?.images.map((image) => image.id)).toEqual(["keep-img", "overflow-img"]);
    expect(afterQuota?.persistedAttachments.map((attachment) => attachment.id)).toEqual([
      "keep-img",
    ]);
    expect(afterQuota?.nonPersistedImageIds).toEqual(["overflow-img"]);

    // Verify real localStorage kept imgKeep and the updated prompt, with zero dangling refs or orphans.
    const manifest = readRealManifest();
    expect(manifest?.state.draftsByThreadKey[threadKey]?.prompt).toBe(
      "updated prompt must survive quota failure",
    );
    expect(manifest?.state.draftsByThreadKey[threadKey]?.attachments).toHaveLength(1);
    expect(manifest?.state.draftsByThreadKey[threadKey]?.attachments[0]?.id).toBe("keep-img");
    expect(window.localStorage.getItem(keepStorageKey)).toBe(imgKeep.persisted.dataUrl);
    expect(listRealDraftImageKeys()).toEqual([keepStorageKey]);

    // Free real Chromium quota and retry; both images should persist cleanly.
    window.localStorage.removeItem(QUOTA_FILLER_KEY);
    await store.syncPersistedAttachments(threadRef, [imgKeep.persisted, imgOverflow.persisted]);

    const recovered = useComposerDraftStore.getState().getComposerDraft(threadRef);
    expect(recovered?.persistedAttachments.map((attachment) => attachment.id)).toEqual([
      "keep-img",
      "overflow-img",
    ]);
    expect(recovered?.nonPersistedImageIds).toEqual([]);
    expect(listRealDraftImageKeys()).toHaveLength(2);
  });

  it("replaces a large image under tight real Chromium quota without losing data or creating dangling refs", async () => {
    await using _env = await setupBrowserDraftEnv();
    fillRealLocalStorageLeaving(260_000);

    const threadRef = scopeThreadRef(ENV_ID, ThreadId.make("real-replace-thread"));
    const imgOld = makeTestAttachment("replace-old", 180_000, "R");
    const imgNew = makeTestAttachment("replace-new", 180_000, "N");

    const store = useComposerDraftStore.getState();
    store.setPrompt(threadRef, "swap image");
    store.addImage(threadRef, imgOld.image);
    await store.syncPersistedAttachments(threadRef, [imgOld.persisted]);

    const oldKeys = listRealDraftImageKeys();
    expect(oldKeys).toHaveLength(1);

    // Remaining space (~80KB) cannot hold imgNew (180KB) until imgOld is freed after manifest commit.
    store.removeImage(threadRef, imgOld.image.id);
    store.addImage(threadRef, imgNew.image);
    await store.syncPersistedAttachments(threadRef, [imgNew.persisted]);

    const currentDraft = useComposerDraftStore.getState().getComposerDraft(threadRef);
    expect(currentDraft?.persistedAttachments.map((attachment) => attachment.id)).toEqual([
      "replace-new",
    ]);
    expect(currentDraft?.nonPersistedImageIds).toEqual([]);

    const newKeys = listRealDraftImageKeys();
    expect(newKeys).toHaveLength(1);
    expect(newKeys[0]).not.toBe(oldKeys[0]);
    expect(window.localStorage.getItem(newKeys[0] as string)).toBe(imgNew.persisted.dataUrl);

    // Rehydrate from real localStorage and confirm the replaced image survives reload.
    await useComposerDraftStore.persist.rehydrate();
    await drainCrossTabLock();
    const rehydrated = useComposerDraftStore.getState().getComposerDraft(threadRef);
    expect(rehydrated?.prompt).toBe("swap image");
    expect(rehydrated?.persistedAttachments.map((attachment) => attachment.id)).toEqual([
      "replace-new",
    ]);
  });

  it("does not accidentally delete fresh in-flight image keys during rehydrate while pruning expired orphans", async () => {
    await using _env = await setupBrowserDraftEnv();
    const threadRef = scopeThreadRef(ENV_ID, ThreadId.make("rehydrate-gc-thread"));
    const liveImg = makeTestAttachment("live-gc", 500, "L");
    const store = useComposerDraftStore.getState();
    store.setPrompt(threadRef, "keep live");
    store.addImage(threadRef, liveImg.image);
    await store.syncPersistedAttachments(threadRef, [liveImg.persisted]);

    const liveKey = listRealDraftImageKeys()[0] as string;
    // Simulate another tab staging a fresh image key right before writing its manifest.
    const peerHelper = createComposerDraftImageStorage(window.localStorage);
    const { images: stagedMap } = peerHelper.extract({
      draftsByThreadKey: {
        peer: {
          attachments: [{ dataUrl: makeTestAttachment("fresh-peer", 400, "P").persisted.dataUrl }],
        },
      },
    });
    const freshInFlightKey = Array.from(stagedMap.keys())[0] as string;
    window.localStorage.setItem(freshInFlightKey, stagedMap.get(freshInFlightKey) as string);

    const expiredOrphanKey = `${COMPOSER_DRAFT_IMAGE_KEY_PREFIX}1000000-00000000-0000-4000-8000-000000000042`;
    window.localStorage.setItem(expiredOrphanKey, "data:image/png;base64,OLD");

    await useComposerDraftStore.persist.rehydrate();
    await drainCrossTabLock();

    expect(window.localStorage.getItem(liveKey)).toBe(liveImg.persisted.dataUrl);
    expect(window.localStorage.getItem(freshInFlightKey)).toBe(stagedMap.get(freshInFlightKey));
    expect(window.localStorage.getItem(expiredOrphanKey)).toBeNull();
  });
});
