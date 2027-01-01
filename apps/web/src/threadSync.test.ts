import { describe, expect, it } from "vite-plus/test";

import {
  resolveThreadSyncError,
  resolveThreadSyncPhase,
  threadSyncErrorLabel,
  threadSyncLabel,
} from "./threadSync";

describe("threadSync", () => {
  it("resolves loading and syncing phases when there is no sync error", () => {
    expect(
      resolveThreadSyncPhase({
        detailExists: false,
        shellExists: true,
        status: "empty",
      }),
    ).toBe("loading");
    expect(
      resolveThreadSyncPhase({
        detailExists: true,
        shellExists: true,
        status: "cached",
      }),
    ).toBe("syncing");
    expect(
      resolveThreadSyncPhase({
        detailExists: true,
        shellExists: true,
        status: "synchronizing",
      }),
    ).toBe("syncing");
    expect(
      resolveThreadSyncPhase({
        detailExists: true,
        shellExists: true,
        status: "live",
      }),
    ).toBeNull();
    expect(
      resolveThreadSyncPhase({
        detailExists: false,
        shellExists: false,
        status: "empty",
      }),
    ).toBeNull();
  });

  it("suppresses sync phase when a sync error is active", () => {
    expect(
      resolveThreadSyncPhase({
        detailExists: true,
        shellExists: true,
        status: "cached",
        error: "Could not synchronize the thread.",
      }),
    ).toBeNull();
    expect(
      resolveThreadSyncPhase({
        detailExists: false,
        shellExists: true,
        status: "empty",
        error: "Could not synchronize the thread.",
      }),
    ).toBeNull();
  });

  it("resolves visible thread sync errors except when unavailable or deleted", () => {
    expect(
      resolveThreadSyncError({
        error: "Could not synchronize the thread.",
        environmentUnavailable: false,
        status: "cached",
      }),
    ).toBe("Could not synchronize the thread.");
    expect(
      resolveThreadSyncError({
        error: "Could not synchronize the thread.",
        environmentUnavailable: true,
        status: "cached",
      }),
    ).toBeNull();
    expect(
      resolveThreadSyncError({
        error: "Could not synchronize the thread.",
        environmentUnavailable: false,
        status: "deleted",
      }),
    ).toBeNull();
    expect(
      resolveThreadSyncError({
        error: "   ",
        environmentUnavailable: false,
        status: "empty",
      }),
    ).toBeNull();
  });

  it("formats thread sync and error labels", () => {
    expect(threadSyncLabel("loading")).toBe("Loading messages...");
    expect(threadSyncLabel("syncing")).toBe("Syncing messages...");
    expect(threadSyncErrorLabel("Could not synchronize the thread.")).toBe(
      "Could not synchronize the thread.",
    );
    expect(threadSyncErrorLabel("Custom server failure")).toBe("Custom server failure");
  });
});
