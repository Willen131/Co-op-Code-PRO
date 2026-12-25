import { CommandId, EnvironmentId, ThreadId } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  makeUnconfirmedSideChatForks,
  sideChatHasStarted,
  type UnconfirmedSideChatForkStorage,
} from "./unconfirmedSideChatFork.ts";

function memoryStorage(options: { throwOnWrite?: boolean } = {}): UnconfirmedSideChatForkStorage {
  const map = new Map<string, string>();
  return {
    getItem: (key) => map.get(key) ?? null,
    setItem: (key, value) => {
      if (options.throwOnWrite) throw new Error("quota");
      map.set(key, value);
    },
    removeItem: (key) => {
      if (options.throwOnWrite) throw new Error("quota");
      map.delete(key);
    },
  };
}

describe("makeUnconfirmedSideChatForks", () => {
  const parent = {
    environmentId: EnvironmentId.make("env-1"),
    threadId: ThreadId.make("parent-1"),
  };
  const fork = {
    targetThreadId: ThreadId.make("fork-1"),
    commandId: CommandId.make("cmd-1"),
  };

  it("persists across reloads and drops once the side chat has started", () => {
    const storage = memoryStorage();
    const first = makeUnconfirmedSideChatForks(() => storage);
    first.write(parent, fork);

    const reloaded = makeUnconfirmedSideChatForks(() => storage);
    expect(reloaded.readReusable(parent, () => null)).toEqual(fork);
    expect(
      reloaded.readReusable(parent, () => ({ latestRun: null, latestUserMessageAt: null })),
    ).toEqual(fork);

    expect(
      reloaded.readReusable(parent, () => ({ latestRun: { id: "r1" }, latestUserMessageAt: null })),
    ).toBeNull();
    expect(reloaded.readReusable(parent, () => null)).toBeNull();
  });

  it("keeps in-memory writes authoritative when storage throws", () => {
    const broken = memoryStorage({ throwOnWrite: true });
    const forks = makeUnconfirmedSideChatForks(() => broken);
    forks.write(parent, fork);
    expect(forks.readReusable(parent, () => null)).toEqual(fork);
    forks.write(parent, null);
    expect(forks.readReusable(parent, () => null)).toBeNull();
  });

  it("detects started side chats by run or user message", () => {
    expect(sideChatHasStarted({ latestRun: null, latestUserMessageAt: null })).toBe(false);
    expect(sideChatHasStarted({ latestRun: "run", latestUserMessageAt: null })).toBe(true);
    expect(sideChatHasStarted({ latestRun: null, latestUserMessageAt: "2026-01-01" })).toBe(true);
  });
});
