import {
  EnvironmentId,
  ThreadId,
  type PreviewEvent,
  type PreviewListResult,
  type PreviewSessionSnapshot,
} from "@coop-code/contracts";
import { AsyncResult, Atom } from "effect/reactivity";
import { createElement } from "react";
import { describe, expect, it, vi } from "vite-plus/test";

import { act, fakeTimers, render } from "../../../test/render";

// Only the transport is substituted. The hook, atom registry and preview
// store run unchanged, including idle-TTL node removal.
type ListResult = AsyncResult.AsyncResult<PreviewListResult, never>;
type EventResult = AsyncResult.AsyncResult<PreviewEvent, never>;
const harness = vi.hoisted(() => ({
  lists: new Map<string, { requests: number; atom: Atom.Writable<ListResult> }>(),
  events: new Map<string, Atom.Writable<EventResult>>(),
}));

vi.mock("~/env", () => ({ isElectron: true }));

vi.mock("~/state/preview", async () => {
  const { AsyncResult, Atom } = await import("effect/reactivity");
  return {
    previewEnvironment: {
      list: (target: { input: { threadId: string } }) => {
        const key = target.input.threadId;
        let entry = harness.lists.get(key);
        if (!entry) {
          let current: ListResult = AsyncResult.initial();
          const created = {
            requests: 0,
            atom: Atom.writable(
              () => {
                created.requests += 1;
                return AsyncResult.waiting(current);
              },
              (ctx, value: ListResult) => {
                current = value;
                ctx.setSelf(value);
              },
            ),
          };
          entry = created;
          harness.lists.set(key, entry);
        }
        return entry.atom;
      },
      events: (target: { environmentId: string }) => {
        let atom = harness.events.get(target.environmentId);
        if (!atom) {
          atom = Atom.make<EventResult>(AsyncResult.initial());
          harness.events.set(target.environmentId, atom);
        }
        return atom;
      },
    },
  };
});

import {
  beginPreviewSessionClose,
  cancelPreviewSessionClose,
  readThreadPreviewState,
  reconcilePreviewServerSessions,
  resetPreviewStateForTests,
} from "~/previewStateStore";
import { AppAtomRegistryProvider, appAtomRegistry } from "~/rpc/atomRegistry";
import { previewEnvironment } from "~/state/preview";
import { useDesktopHostedPreviewSessions, usePreviewSession } from "./usePreviewSession";

function failedEvent(threadId: ThreadId, serverEpoch: string, revision: number): EventResult {
  return AsyncResult.success({
    threadId,
    tabId: "unknown",
    serverEpoch,
    revision,
    type: "failed",
    createdAt: "2026-10-02T00:00:00.000Z",
    url: "https://example.com",
    title: "",
    code: -1,
    description: "failed",
  });
}

describe("desktop-hosted preview session sync", () => {
  it.each(["mounted", "idle", "cold", "restart", "restart-twice"])(
    "confirms an unknown failure before releasing the list (%s)",
    async (scenario) => {
      resetPreviewStateForTests();
      const environmentId = EnvironmentId.make(`preview-sync-${scenario}`);
      const threadId = ThreadId.make(`thread-sync-${scenario}`);
      const ref = { environmentId, threadId };
      function Chat() {
        usePreviewSession(ref);
        return null;
      }
      function Desktop({ chat }: { chat: boolean }) {
        useDesktopHostedPreviewSessions(environmentId);
        return chat ? createElement(Chat) : null;
      }
      const tree = (chat: boolean) =>
        createElement(AppAtomRegistryProvider, null, createElement(Desktop, { chat }));
      // Neither sync hook uses routing.
      await using screen = await render(tree(scenario === "mounted" || scenario === "idle"), {
        router: false,
      });
      using _timers = fakeTimers();
      const atom = previewEnvironment.list({ environmentId, input: { threadId } });
      const list = harness.lists.get(threadId)!;
      const answer = (serverEpoch: string, revision: number) =>
        act(async () => {
          appAtomRegistry.set(
            list.atom,
            AsyncResult.success({ serverEpoch, revision, sessions: [] }),
          );
        });
      const restarting = scenario === "restart" || scenario === "restart-twice";
      if (!restarting) {
        if (scenario === "cold") appAtomRegistry.get(atom);
        await answer("first", scenario === "cold" ? 2 : 1);
        if (scenario === "idle") await screen.rerender(tree(false));
      }
      await act(async () => {
        appAtomRegistry.set(harness.events.get(environmentId)!, failedEvent(threadId, "first", 2));
      });
      if (scenario === "mounted") await screen.rerender(tree(false));
      if (restarting) {
        expect(list.requests).toBe(1);
        await answer("second", 0);
      }
      await act(async () => vi.advanceTimersByTime(5_000));
      expect(appAtomRegistry.getNodes().has(list.atom)).toBe(true);
      expect(list.requests).toBe(2);
      if (scenario === "restart-twice") {
        await answer("third", 0);
        expect(appAtomRegistry.getNodes().has(list.atom)).toBe(true);
        expect(list.requests).toBe(3);
        await answer("third", 0);
      } else if (scenario === "restart") await answer("second", 0);
      else await answer("first", 2);
      await act(async () => vi.advanceTimersByTime(5_000));
      expect(appAtomRegistry.getNodes().has(list.atom)).toBe(false);
      expect(list.requests).toBe(scenario === "restart-twice" ? 3 : 2);
      resetPreviewStateForTests();
    },
  );

  it("waits for a current empty list after a failure for an unknown tab", async () => {
    resetPreviewStateForTests();
    const environmentId = EnvironmentId.make("preview-sync-empty");
    const threadId = ThreadId.make("thread-sync-empty");
    const ref = { environmentId, threadId };
    previewEnvironment.events({ environmentId, input: {} });
    const events = harness.events.get(environmentId)!;
    const fail = (serverEpoch: string, revision: number) =>
      appAtomRegistry.set(events, failedEvent(threadId, serverEpoch, revision));
    reconcilePreviewServerSessions(ref, { serverEpoch: "old", revision: 1, sessions: [] });
    fail("old", 2);
    function DesktopSessionSync() {
      useDesktopHostedPreviewSessions(environmentId);
      return null;
    }
    // This hook only subscribes to the environment.
    await using _screen = await render(
      createElement(AppAtomRegistryProvider, null, createElement(DesktopSessionSync)),
      { router: false },
    );
    using _timers = fakeTimers();
    const list = harness.lists.get(threadId)!.atom;
    const answer = (serverEpoch: string, revision: number) =>
      appAtomRegistry.set(list, AsyncResult.success({ serverEpoch, revision, sessions: [] }));
    const mountedAfterIdle = async () => {
      await act(async () => vi.advanceTimersByTime(5_000));
      return appAtomRegistry.getNodes().has(list);
    };

    expect(await mountedAfterIdle()).toBe(true);
    fail("new", 1);
    answer("old", 3);
    expect(await mountedAfterIdle()).toBe(true);
    fail("new", 2);
    answer("old", 3);
    expect(await mountedAfterIdle()).toBe(true);
    answer("new", 1);
    expect(await mountedAfterIdle()).toBe(true);
    fail("new", 3);
    const requests = () => harness.lists.get(threadId)!.requests;
    const beforeStale = requests();
    answer("new", 2);
    expect(await mountedAfterIdle()).toBe(true);
    expect(requests()).toBe(beforeStale + 1);
    answer("new", 2);
    expect(await mountedAfterIdle()).toBe(true);
    expect(requests()).toBe(beforeStale + 1);
    answer("new", 3);
    expect(await mountedAfterIdle()).toBe(false);
    resetPreviewStateForTests();
  });

  it("stops syncing a thread once its last tab closes and resumes when a tab opens again", async () => {
    resetPreviewStateForTests();
    const ref = {
      environmentId: EnvironmentId.make("preview-sync-release"),
      threadId: ThreadId.make("thread-sync-release"),
    };
    previewEnvironment.events({ environmentId: ref.environmentId, input: {} });
    previewEnvironment.list({
      environmentId: ref.environmentId,
      input: { threadId: ref.threadId },
    });
    const events = harness.events.get(ref.environmentId)!;
    const listAtom = harness.lists.get(ref.threadId)!.atom;
    const listRequests = () => harness.lists.get(ref.threadId)!.requests;
    const isListMounted = () => appAtomRegistry.getNodes().has(listAtom);
    const snapshot = (tabId: string): PreviewSessionSnapshot => ({
      threadId: ref.threadId,
      tabId,
      navStatus: { _tag: "Idle" },
      canGoBack: false,
      canGoForward: false,
      updatedAt: "2026-10-02T00:00:00.000Z",
    });
    let revision = 0;
    const emit = (type: "opened" | "closed", tabId: string) =>
      act(async () => {
        revision += 1;
        const base = {
          threadId: ref.threadId,
          tabId,
          serverEpoch: "epoch-1",
          revision,
          createdAt: "2026-10-02T00:00:00.000Z",
        };
        appAtomRegistry.set(
          events,
          AsyncResult.success(
            type === "opened" ? { ...base, type, snapshot: snapshot(tabId) } : { ...base, type },
          ),
        );
      });

    function DesktopSessionSync() {
      useDesktopHostedPreviewSessions(ref.environmentId);
      return null;
    }
    // The hook renders nothing and never reads or changes the route.
    await using _screen = await render(
      createElement(AppAtomRegistryProvider, null, createElement(DesktopSessionSync)),
      { router: false },
    );
    using _timers = fakeTimers();

    await emit("opened", "first");
    await emit("opened", "second");
    appAtomRegistry.set(
      listAtom,
      AsyncResult.success({
        serverEpoch: "epoch-1",
        revision,
        sessions: [snapshot("first"), snapshot("second")],
      }),
    );
    expect(listRequests()).toBe(1);

    // One tab is still open, so the thread keeps syncing.
    await emit("closed", "first");
    await act(async () => vi.advanceTimersByTime(5_000));
    expect(isListMounted()).toBe(true);

    await emit("closed", "second");
    await act(async () => vi.advanceTimersByTime(5_000));
    expect(readThreadPreviewState(ref).sessions).toEqual({});
    expect(isListMounted()).toBe(false);

    await emit("opened", "third");
    expect(listRequests()).toBe(2);
    expect(Object.keys(readThreadPreviewState(ref).sessions)).toEqual(["third"]);
    await emit("closed", "third");
    expect(readThreadPreviewState(ref).sessions).toEqual({});
    await emit("opened", "fourth");
    beginPreviewSessionClose(ref, "fourth");
    await act(async () => vi.advanceTimersByTime(5_000));
    expect(isListMounted()).toBe(true);
    cancelPreviewSessionClose(ref, snapshot("fourth"), "fourth");
    await emit("closed", "fourth");
    await act(async () => vi.advanceTimersByTime(5_000));
    expect(isListMounted()).toBe(false);
    resetPreviewStateForTests();
  });
});
