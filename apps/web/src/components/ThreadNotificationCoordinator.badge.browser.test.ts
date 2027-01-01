import type { AnyRouter } from "@tanstack/react-router";
import { scopedThreadKey } from "@coop-code/client-runtime/environment";
import { EnvironmentId, ThreadId } from "@coop-code/contracts";
import { threadKey } from "@coop-code/client-runtime/state/entities";
import * as DateTime from "effect/DateTime";
import * as Option from "effect/Option";
import { Atom, AtomRegistry } from "effect/reactivity";
import { expect, it, vi } from "vite-plus/test";

import { fakeTimers, stubGlobal } from "../../test/render";
import { useUiStateStore } from "../uiStateStore";
import { RELEASED_COMPLETION_GRACE_MS } from "./ThreadNotificationCoordinator.logic";

const state = vi.hoisted(() => ({
  mode: "notifications",
  inApp: false,
  subagentCompletion: false,
  toast: vi.fn(),
  closeToast: vi.fn(),
  shells: null as unknown as { set: (id: string, value: unknown) => void },
  navigate: vi.fn(),
  sound: vi.fn(),
  badge: vi.fn(),
  settingsListeners: new Set<() => void>(),
}));
vi.mock(import("./ui/toast"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    toastManager: {
      ...actual.toastManager,
      add: state.toast as never,
      close: state.closeToast as never,
    },
  };
});
vi.mock(import("../state/shell"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    environmentShell: {
      ...actual.environmentShell,
      stateValueAtom: ((id: string) => shellAtom(id)) as never,
    },
  };
});
vi.mock(import("../state/presentation"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    environmentSummaries: {
      ...actual.environmentSummaries,
      // Read lazily: the factory runs before this module's own bindings exist.
      get environmentIdsAtom() {
        return environmentIdsAtom as never;
      },
    },
  };
});
vi.mock(import("../state/threads"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    environmentThreadShells: {
      ...actual.environmentThreadShells,
      pendingSubagentRequestsAtom: ((id: string) => requestsAtom(id)) as never,
      get delegatedUnderParentAtom() {
        return delegatedAtom as never;
      },
    },
  };
});
vi.mock(import("../hooks/useSettings"), async (original) => ({
  ...(await original()),
  subscribeClientSettings: ((listener: () => void) => {
    state.settingsListeners.add(listener);
    return () => state.settingsListeners.delete(listener);
  }) as never,
  getClientSettings: (() => ({
    notificationMode: state.mode,
    inAppNotificationsEnabled: state.inApp,
    subagentCompletionNotificationsEnabled: state.subagentCompletion,
  })) as never,
}));
vi.mock(import("../threadNotifications"), async (original) => ({
  ...(await original()),
  playNotificationSound: state.sound,
  unlockNotificationAudio: vi.fn(),
  setNotificationBadge: state.badge,
}));

import { startThreadNotifications } from "./ThreadNotificationCoordinator";

let registry: AtomRegistry.AtomRegistry;
const shellAtom = Atom.family((_id: string) => Atom.make<unknown>(null));
const environmentIdsAtom = Atom.make<ReadonlyArray<string>>([]);
const requestsAtom = Atom.family((_id: string) => Atom.make(new Map<string, string>()));
const delegatedAtom = Atom.make<ReadonlySet<string>>(new Set<string>());
state.shells = { set: (id, value) => registry.set(shellAtom(id), value) };

class TestNotification extends EventTarget {
  static permission = "granted";
  static sent: TestNotification[] = [];
  close = vi.fn();
  get tag() {
    return this.options.tag ?? "";
  }
  constructor(
    readonly title: string,
    readonly options: NotificationOptions,
  ) {
    super();
    TestNotification.sent.push(this);
  }
}

const thread = {
  id: "thread",
  title: "Test thread",
  archivedAt: null as string | null,
  hasPendingApprovals: false,
  hasPendingUserInput: false,
  pendingRequestId: "request-1",
  session: null as { status: string } | null,
  latestTurn: { turnId: "turn", state: "running", completedAt: null as string | null },
};
let focused = false;
let visibility = "visible";

const SHELL_NOW = DateTime.makeUnsafe("2026-09-13T07:00:00.000Z");

function toV2ThreadShell(input: typeof thread) {
  const latestTurn = input.latestTurn;
  return {
    id: input.id,
    projectId: "project",
    title: input.title,
    providerInstanceId: "codex",
    modelSelection: { instanceId: "codex", model: "gpt-5.4" },
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
    activeProviderThreadId: null,
    lineage: {
      rootThreadId: input.id,
      parentThreadId: null,
      relationshipToParent: null,
    },
    forkedFrom: null,
    createdBy: "user",
    creationSource: "web",
    latestRunId: latestTurn.turnId,
    activeRunId: null,
    status:
      latestTurn.state === "completed"
        ? "completed"
        : latestTurn.state === "error" || input.session?.status === "error"
          ? "failed"
          : "running",
    pendingRuntimeRequest: input.hasPendingUserInput
      ? { id: input.pendingRequestId, kind: "user_input", createdAt: SHELL_NOW }
      : input.hasPendingApprovals
        ? { id: input.pendingRequestId, kind: "command", createdAt: SHELL_NOW }
        : null,
    latestVisibleMessage: null,
    latestUserMessageAt: null,
    hasActionableProposedPlan: false,
    itemCount: 0,
    visibleItemCount: 0,
    createdAt: SHELL_NOW,
    updatedAt: SHELL_NOW,
    latestRunRequestedAt: SHELL_NOW,
    latestRunStartedAt: SHELL_NOW,
    latestRunCompletedAt: latestTurn.completedAt
      ? DateTime.makeUnsafe(latestTurn.completedAt)
      : undefined,
    archivedAt: input.archivedAt ? DateTime.makeUnsafe(input.archivedAt) : null,
    settledOverride: null,
    settledAt: null,
    lastVisitedAt: null,
    deletedAt: null,
  };
}

function shell(overrides: Partial<typeof thread> = {}, ...others: Partial<typeof thread>[]) {
  return {
    status: "live",
    snapshot: Option.some({
      threads: [overrides, ...others].map((override) =>
        toV2ThreadShell({ ...thread, ...override }),
      ),
    }),
  };
}
// The mocked modules read `state` and the focus flags, so every test resets them before
// starting the service.
function setup() {
  vi.clearAllMocks();
  const stack = new AsyncDisposableStack();
  registry = AtomRegistry.make();
  const testRegistry = registry;
  stack.defer(() => testRegistry.dispose());
  state.mode = "notifications";
  state.inApp = false;
  state.subagentCompletion = false;
  state.settingsListeners.clear();
  useUiStateStore.setState({ threadLastVisitedAtById: {} });
  registry.set(environmentIdsAtom, ["one", "two"]);
  state.shells.set("one", shell());
  state.shells.set("two", shell());
  focused = false;
  visibility = "visible";
  TestNotification.permission = "granted";
  TestNotification.sent = [];
  stack.use(stubGlobal("Notification", TestNotification));
  stack.use(vi.spyOn(window, "focus").mockImplementation(() => undefined));
  stack.use(vi.spyOn(document, "hasFocus").mockImplementation(() => focused));
  stack.use(
    vi
      .spyOn(document, "visibilityState", "get")
      .mockImplementation(() => visibility as DocumentVisibilityState),
  );
  const routeListeners = new Set<() => void>();
  const route = { params: {} as Record<string, string> };
  const router = {
    state: { matches: [route] },
    navigate: state.navigate,
    subscribe: (_event: string, listener: () => void) => {
      routeListeners.add(listener);
      return () => routeListeners.delete(listener);
    },
  } as unknown as AnyRouter;
  return {
    start: () => {
      stack.defer(startThreadNotifications(testRegistry, router));
    },
    setEnvironmentIds: (ids: ReadonlyArray<string>) => testRegistry.set(environmentIdsAtom, ids),
    openThread: (environmentId: string, threadId: string) => {
      route.params = { environmentId, threadId };
      for (const listener of routeListeners) listener();
    },
    changeSettings: () => {
      for (const listener of state.settingsListeners) listener();
    },
    [Symbol.asyncDispose]: () => stack.disposeAsync(),
  };
}

it.each(["hasPendingApprovals", "hasPendingUserInput"] as const)(
  "badges %s and clears when notifications are disabled",
  async (flag) => {
    await using app = setup();
    app.start();
    state.shells.set("one", shell({ [flag]: true }));
    expect(state.badge).toHaveBeenLastCalledWith(1);
    const notification = TestNotification.sent[0]!;
    notification.dispatchEvent(new Event("click"));
    expect(state.navigate).toHaveBeenCalledWith({
      to: "/$environmentId/$threadId",
      params: { environmentId: EnvironmentId.make("one"), threadId: "thread" },
    });
    state.mode = "sound";
    app.changeSettings();
    expect(state.badge).toHaveBeenLastCalledWith(0);
    expect(notification.close).toHaveBeenCalled();
  },
);

it.each(["hasPendingApprovals", "hasPendingUserInput"] as const)(
  "notifies once per %s request, not again as queued runs start behind it",
  async (flag) => {
    await using app = setup();
    app.start();
    const waiting = (turnId: string, pendingRequestId: string) =>
      shell({
        [flag]: true,
        pendingRequestId,
        latestTurn: { turnId, state: "running", completedAt: null },
      });
    state.shells.set("one", waiting("turn-1", "request-1"));
    state.shells.set("one", waiting("turn-2", "request-1"));
    state.shells.set("one", waiting("turn-2", "request-2"));
    const title = flag === "hasPendingApprovals" ? "Approval needed" : "Input needed";
    expect(TestNotification.sent.map(({ title }) => title)).toEqual([title, title]);
  },
);

it("routes native clicks to the scoped thread and falls back only for a live delivery", async () => {
  type Target = { environmentId: string; threadId: string };
  type Failure = Target & { deliveryId: string };
  const activations = new Set<(value: Target) => void>();
  const failures = new Set<(value: Failure) => void>();
  const show = vi.fn(async (_input: Failure) => true);
  const dismiss = vi.fn(async () => undefined);
  using _bridge = stubGlobal("desktopBridge", {
    showThreadNotification: show,
    dismissThreadNotification: dismiss,
    onThreadNotificationActivated(listener: (value: Target) => void) {
      activations.add(listener);
      return () => activations.delete(listener);
    },
    onThreadNotificationFailed(listener: (value: Failure) => void) {
      failures.add(listener);
      return () => failures.delete(listener);
    },
  });
  {
    await using app = setup();
    app.start();
    const ref = { environmentId: "one", threadId: "thread" };
    state.shells.set("one", shell({ hasPendingApprovals: true }));
    expect(show).toHaveBeenCalledWith(
      expect.objectContaining({ ...ref, title: "Approval needed" }),
    );
    const first = show.mock.calls[0]![0].deliveryId;
    expect(first).toEqual(expect.any(String));
    expect(first.length).toBeGreaterThan(0);
    expect(activations.size).toBe(1);
    expect(failures.size).toBe(1);
    expect(TestNotification.sent).toHaveLength(0);
    for (const activate of activations) activate({ ...ref, threadId: "../invalid" });
    expect(state.navigate).not.toHaveBeenCalled();
    for (const activate of activations) activate(ref);
    expect(state.navigate).toHaveBeenCalledWith({ to: "/$environmentId/$threadId", params: ref });
    expect(dismiss).toHaveBeenCalledWith(ref);
    for (const fail of failures) fail({ ...ref, deliveryId: first });
    expect(TestNotification.sent).toHaveLength(0);
    state.shells.set("two", shell({ hasPendingUserInput: true }));
    const other = { ...ref, environmentId: "two" };
    const previous = show.mock.calls[1]![0].deliveryId;
    state.shells.set("two", shell({ hasPendingUserInput: true, pendingRequestId: "replacement" }));
    expect(show).toHaveBeenCalledTimes(3);
    const latest = show.mock.calls[2]![0].deliveryId;
    expect(latest).not.toBe(previous);
    for (const fail of failures) fail({ ...other, deliveryId: previous });
    expect(TestNotification.sent).toHaveLength(0);
    for (const fail of failures) fail({ ...other, deliveryId: latest });
    expect(TestNotification.sent).toHaveLength(1);
    expect(TestNotification.sent[0]?.options.icon).toBe("/icon-192x192.png");
  }
  expect(activations.size).toBe(0);
  expect(failures.size).toBe(0);
});

it("withdraws stale native notifications on openThread after renderer recreation without duplicates", async () => {
  type Target = { environmentId: string; threadId: string };
  const activations = new Set<(value: Target) => void>();
  const show = vi.fn(async () => true);
  const dismiss = vi.fn(async (_target: Target) => undefined);
  using _bridge = stubGlobal("desktopBridge", {
    showThreadNotification: show,
    dismissThreadNotification: dismiss,
    onThreadNotificationActivated(listener: (value: Target) => void) {
      activations.add(listener);
      return () => activations.delete(listener);
    },
    onThreadNotificationFailed: () => () => undefined,
  });
  await using app = setup();
  app.start();

  app.openThread("one", "../invalid");
  expect(dismiss).not.toHaveBeenCalled();

  const firstRef = { environmentId: "one", threadId: "thread" };
  app.openThread(firstRef.environmentId, firstRef.threadId);
  expect(dismiss).toHaveBeenCalledTimes(1);
  expect(dismiss).toHaveBeenLastCalledWith(firstRef);

  focused = true;
  window.dispatchEvent(new Event("focus"));
  document.dispatchEvent(new Event("visibilitychange"));
  app.openThread(firstRef.environmentId, firstRef.threadId);
  expect(dismiss).toHaveBeenCalledTimes(1);

  const secondRef = { environmentId: "two", threadId: "thread" };
  for (const activate of activations) activate(secondRef);
  app.openThread(secondRef.environmentId, secondRef.threadId);
  expect(dismiss).toHaveBeenCalledTimes(2);
  expect(dismiss).toHaveBeenLastCalledWith(secondRef);

  focused = false;
  state.shells.set("one", shell({ hasPendingApprovals: true }));
  expect(show).toHaveBeenCalledTimes(1);
  app.openThread(firstRef.environmentId, firstRef.threadId);
  focused = true;
  window.dispatchEvent(new Event("focus"));
  expect(dismiss).toHaveBeenCalledTimes(3);
  expect(dismiss).toHaveBeenLastCalledWith(firstRef);
});

it.each(["archived", "deleted", "removed"])(
  "withdraws only the %s thread's notifications on a live snapshot",
  async (reason) => {
    await using app = setup();
    app.start();
    state.shells.set("one", shell({ hasPendingApprovals: true }));
    state.shells.set("two", shell({ hasPendingApprovals: true }));
    expect(TestNotification.sent).toHaveLength(2);
    const [retired, unaffected] = TestNotification.sent;
    state.shells.set("one", { status: "disconnected", snapshot: Option.none() });
    expect(retired!.close).not.toHaveBeenCalled();
    if (reason === "removed") publish("one");
    else {
      const item = toV2ThreadShell({ ...thread, hasPendingApprovals: true });
      publish("one", { ...item, [reason === "archived" ? "archivedAt" : "deletedAt"]: SHELL_NOW });
    }
    expect(retired!.close).toHaveBeenCalledTimes(1);
    expect(unaffected!.close).not.toHaveBeenCalled();
    retired!.dispatchEvent(new Event("click"));
    expect(state.navigate).not.toHaveBeenCalled();
  },
);

it("suppresses a late fallback after navigation and uses a card if both OS channels fail", async () => {
  const pending = Promise.withResolvers<boolean>();
  const show = vi.fn(() => pending.promise);
  using _bridge = stubGlobal("desktopBridge", {
    showThreadNotification: show,
    onThreadNotificationActivated: () => () => undefined,
    dismissThreadNotification: async () => undefined,
  });
  await using app = setup();
  state.inApp = true;
  app.start();
  state.shells.set("one", shell({ hasPendingApprovals: true }));
  expect(show).toHaveBeenCalledTimes(1);
  app.openThread("one", "thread");
  pending.resolve(false);
  TestNotification.permission = "denied";
  state.shells.set("two", shell({ hasPendingUserInput: true }));
  await vi.waitFor(() => expect(state.toast).toHaveBeenCalledTimes(1));
  expect(state.toast).toHaveBeenCalledWith(expect.objectContaining({ title: "Input needed" }));
  expect(TestNotification.sent).toHaveLength(0);
});

it("presents completion notifications and sound as soon as the shell completes", async () => {
  await using app = setup();
  state.mode = "notifications-and-sound";
  app.start();
  state.shells.set(
    "one",
    shell({
      latestTurn: { turnId: "turn", state: "completed", completedAt: "2026-09-13T07:00:01.000Z" },
    }),
  );
  expect(TestNotification.sent.map((sent) => sent.title)).toEqual(["Thread completed"]);
  expect(state.sound).toHaveBeenCalledWith("completion", expect.any(Function));
});

it.each([false, true])(
  "presents one completion when a monitor ends with a final wake (disconnected: %s)",
  async (disconnect) => {
    await using app = setup();
    using _timers = fakeTimers();
    state.mode = "notifications-and-sound";
    app.start();
    const watching = (
      turnId: string,
      turnState: string,
      completedAt: string | null,
      latestRunBackgroundWake: boolean,
      pendingBackgroundTasks: ReadonlyArray<{ taskId: string; kind: "monitor" }>,
    ) => ({
      status: "live",
      snapshot: Option.some({
        threads: [
          {
            ...toV2ThreadShell({
              ...thread,
              latestTurn: { turnId, state: turnState, completedAt },
            }),
            latestRunBackgroundWake,
            pendingBackgroundTasks,
          },
        ],
      }),
    });
    const monitor = [{ taskId: "watch", kind: "monitor" as const }];
    const titles = () => TestNotification.sent.map(({ title }) => title);
    state.shells.set(
      "one",
      watching("turn", "completed", "2026-09-13T07:00:01.000Z", false, monitor),
    );
    expect(titles()).toEqual(["Thread completed"]);

    state.shells.set("one", watching("wake", "running", null, true, monitor));
    state.shells.set(
      "one",
      watching("wake", "completed", "2026-09-13T07:00:09.000Z", true, monitor),
    );
    expect(titles()).toEqual(["Thread completed"]);

    // The adapter drains the roster before the final wake starts.
    state.shells.set("one", watching("wake", "completed", "2026-09-13T07:00:09.000Z", true, []));
    expect(titles()).toEqual(["Thread completed"]);
    if (disconnect) {
      state.shells.set("one", {
        ...watching("wake", "completed", "2026-09-13T07:00:09.000Z", true, []),
        status: "cached",
      });
      vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS);
      expect(titles()).toEqual(["Thread completed"]);
    }

    state.shells.set("one", watching("final", "running", null, false, []));
    vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS);
    state.shells.set("one", watching("final", "completed", "2026-09-13T07:00:11.000Z", false, []));
    expect(titles()).toEqual(["Thread completed", "Thread completed"]);
    expect(state.sound).toHaveBeenCalledTimes(2);
  },
);

it.each(["hasPendingApprovals", "hasPendingUserInput"] as const)(
  "notifies for offline completion and %s once across reconnects",
  async (flag) => {
    await using app = setup();
    const asking = { id: "asking", hasPendingApprovals: true };
    const offline = { id: "offline", [flag]: true };
    const done = {
      id: "done",
      latestTurn: {
        turnId: "done-turn",
        state: "completed",
        completedAt: "2026-09-13T07:00:00.000Z",
      },
    };
    state.shells.set("one", shell({ id: "working" }, { id: "asking" }, { id: "offline" }, done));
    app.start();
    state.shells.set("one", shell({ id: "working" }, asking, { id: "offline" }, done));
    state.shells.set("one", {
      ...shell({ id: "working" }, asking, { id: "offline" }, done),
      status: "cached",
    });

    const completed = {
      id: "working",
      latestTurn: { turnId: "turn", state: "completed", completedAt: "2026-09-13T07:05:00.000Z" },
    };
    state.shells.set("one", {
      ...shell(completed, asking, offline, done),
      status: "synchronizing",
    });
    state.shells.set("one", shell(completed, asking, offline, done));

    expect(TestNotification.sent.map(({ title }) => title)).toEqual([
      "Approval needed",
      "Thread completed",
      flag === "hasPendingApprovals" ? "Approval needed" : "Input needed",
    ]);
    state.shells.set("one", { ...shell(completed, asking, offline, done), status: "cached" });
    state.shells.set("one", shell(completed, asking, offline, done));
    expect(TestNotification.sent.map(({ title }) => title)).toEqual([
      "Approval needed",
      "Thread completed",
      flag === "hasPendingApprovals" ? "Approval needed" : "Input needed",
    ]);
  },
);

it.each([false, true])(
  "does not replay a notified completion after reconnect (continued: %s)",
  async (continued) => {
    await using app = setup();
    app.start();
    const completed = shell({
      latestTurn: { turnId: "turn", state: "completed", completedAt: "2026-09-13T07:05:00.000Z" },
    });
    state.shells.set("one", completed);
    state.shells.set("one", { ...completed, status: "cached" });
    expect(TestNotification.sent.map(({ title }) => title)).toEqual(["Thread completed"]);
    state.shells.set("one", continued ? shell() : completed);
    expect(TestNotification.sent.map(({ title }) => title)).toEqual(["Thread completed"]);
  },
);

it("opening a thread or removing its environment closes only its in-app toasts, and disabling notifications closes the rest", async () => {
  await using app = setup();
  state.inApp = true;
  focused = true;
  state.toast
    .mockReturnValueOnce("one-completed")
    .mockReturnValueOnce("one-approval")
    .mockReturnValueOnce("one-other")
    .mockReturnValueOnce("two-completed");
  state.shells.set("one", shell({}, { id: "other" }));
  app.start();
  const completed = {
    latestTurn: { turnId: "turn", state: "completed", completedAt: "2026-09-13T07:01:00Z" },
  };
  state.shells.set("one", shell(completed, { id: "other" }));
  state.shells.set("one", shell({ ...completed, hasPendingApprovals: true }, { id: "other" }));
  state.shells.set(
    "one",
    shell({ ...completed, hasPendingApprovals: true }, { ...completed, id: "other" }),
  );
  state.shells.set("two", shell(completed));
  expect(state.toast).toHaveBeenCalledTimes(4);
  expect(state.badge).toHaveBeenLastCalledWith(3);

  app.openThread("one", "thread");
  expect(state.closeToast.mock.calls).toEqual([["one-completed"], ["one-approval"]]);
  expect(state.badge).toHaveBeenLastCalledWith(3);

  app.setEnvironmentIds(["one"]);
  expect(state.closeToast.mock.calls.slice(2)).toEqual([["two-completed"]]);
  expect(state.badge).toHaveBeenLastCalledWith(2);

  state.mode = "off";
  state.inApp = false;
  app.changeSettings();
  expect(state.closeToast.mock.calls.slice(3)).toEqual([["one-other"]]);
  expect(state.badge).toHaveBeenLastCalledWith(0);
});

const parent = toV2ThreadShell({ ...thread, title: " Parent " });
const done = { ...parent, status: "completed", latestRunCompletedAt: SHELL_NOW };
const child = {
  ...parent,
  id: "child",
  title: "Child",
  lineage: { rootThreadId: parent.id, parentThreadId: parent.id, relationshipToParent: "subagent" },
};
function publish(
  id: string,
  ...threads: ReadonlyArray<{ id: string; status: string } & Record<string, unknown>>
) {
  state.shells.set(id, { status: "live", snapshot: Option.some({ threads }) });
}

it("holds an unchanged parent through child runs and background work but forwards requests", async () => {
  await using app = setup();
  using _timers = fakeTimers();
  app.start();
  publish("one", done, child);
  expect(state.badge).toHaveBeenLastCalledWith(0);
  registry.set(requestsAtom("one"), new Map([[parent.id, "approval"]]));
  expect(TestNotification.sent.map((n) => n.title)).toEqual(["Approval needed"]);
  registry.set(requestsAtom("one"), new Map());
  const waiting = { ...child, status: "completed", pendingBackgroundTasks: [{ kind: "subagent" }] };
  const visitedWhileWaiting = {
    ...done,
    lastVisitedAt: DateTime.makeUnsafe("2026-09-13T07:00:05Z"),
  };
  app.openThread("one", parent.id);
  publish("one", visitedWhileWaiting, waiting);
  app.openThread("two", parent.id);
  expect(TestNotification.sent).toHaveLength(1);
  publish("one", visitedWhileWaiting, { ...child, status: "completed" });
  expect(TestNotification.sent).toHaveLength(1);
  vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS);
  expect(TestNotification.sent.map((n) => n.title)).toEqual([
    "Approval needed",
    "Thread completed",
  ]);
  expect(state.badge).toHaveBeenLastCalledWith(1);
});

it.each(["finish", "disconnect", "remove"])(
  "releases a linked parent on child %s",
  async (event) => {
    await using app = setup();
    using _timers = fakeTimers();
    const delegated = {
      ...parent,
      id: child.id,
      title: child.title,
      delegatedFrom: { environmentId: "one", threadId: parent.id },
    };
    registry.set(
      delegatedAtom,
      new Set([
        threadKey({
          environmentId: EnvironmentId.make("two"),
          threadId: ThreadId.make(child.id),
        }),
      ]),
    );
    publish("two", delegated);
    app.start();
    publish("one", done);
    expect(TestNotification.sent).toHaveLength(0);
    if (event === "finish") publish("two", { ...delegated, status: "completed" });
    else if (event === "remove") app.setEnvironmentIds(["one"]);
    else state.shells.set("two", { status: "cached" });
    expect(TestNotification.sent).toHaveLength(0);
    vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS);
    expect(TestNotification.sent.map((n) => n.title)).toEqual(["Thread completed"]);
  },
);

it.each([{ kind: "command", awaited: true }, { kind: "subagent" }])(
  "waits for $kind before announcing a plan",
  async (task) => {
    await using app = setup();
    using _timers = fakeTimers();
    app.start();
    const plan = { ...done, interactionMode: "plan", hasActionableProposedPlan: true };
    const held = { ...plan, pendingBackgroundTasks: [task] };
    publish("one", held);
    expect(TestNotification.sent).toHaveLength(0);
    expect(state.badge).toHaveBeenLastCalledWith(0);
    publish("one", plan);
    expect(state.badge).toHaveBeenLastCalledWith(0);
    vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS);
    expect(TestNotification.sent.map((n) => n.title)).toEqual(["Plan ready"]);
    expect(state.badge).toHaveBeenLastCalledWith(1);
  },
);

it("delays only completion badges while waiting for delegated work to wake", async () => {
  await using app = setup();
  using _timers = fakeTimers();
  app.start();
  publish("one", { ...done, pendingDelegatedWake: true });
  vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS);
  expect(TestNotification.sent).toHaveLength(0);
  expect(state.badge).toHaveBeenLastCalledWith(0);
  publish("one", done);
  vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS - 1);
  expect(state.badge).toHaveBeenLastCalledWith(0);
  state.shells.set("two", shell({ hasPendingUserInput: true }));
  expect(state.badge).toHaveBeenLastCalledWith(1);
  expect(TestNotification.sent.map((n) => n.title)).toEqual(["Input needed"]);
  vi.advanceTimersByTime(1);
  expect(state.badge).toHaveBeenLastCalledWith(2);
  expect(TestNotification.sent.map((n) => n.title)).toEqual(["Input needed", "Thread completed"]);
});

it.each([
  {
    title: "Approval needed",
    change: { pendingRuntimeRequest: { id: "approval", kind: "command", createdAt: SHELL_NOW } },
  },
  {
    title: "Input needed",
    change: { pendingRuntimeRequest: { id: "input", kind: "user_input", createdAt: SHELL_NOW } },
  },
  { title: "Guest request", change: { pendingGuestMessageCount: 1 } },
  { title: "Thread failed", change: { status: "failed" } },
  { title: "Usage limit reached", change: { status: "failed", lastErrorClass: "usage_limit" } },
])("replaces a pending completion immediately with $title", async ({ title, change }) => {
  await using app = setup();
  using _timers = fakeTimers();
  app.start();
  publish("one", { ...done, pendingDelegatedWake: true });
  publish("one", done);
  expect(state.badge).toHaveBeenLastCalledWith(0);
  publish("one", { ...done, ...change });
  expect(state.badge).toHaveBeenLastCalledWith(1);
  expect(TestNotification.sent.map((n) => n.title)).toEqual([title]);
  vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS);
  expect(TestNotification.sent).toHaveLength(1);
});

it("cancels a parent's completion when its wake starts during the grace", async () => {
  await using app = setup();
  using _timers = fakeTimers();
  state.mode = "notifications-and-sound";
  state.inApp = true;
  app.start();
  publish("one", done, { ...child, status: "completed", pendingDelegatedWake: true });
  publish("one", done);
  publish("one", { ...parent, latestRunId: "wake" });
  vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS);
  expect(TestNotification.sent).toHaveLength(0);
  expect(state.sound).not.toHaveBeenCalled();
  expect(state.toast).not.toHaveBeenCalled();
  expect(state.badge).toHaveBeenLastCalledWith(0);
});

it.each(["parent", "child", "linked"])("announces %s approval on escalation", async (target) => {
  await using app = setup();
  state.mode = "notifications-and-sound";
  if (target === "linked") {
    const ref = { environmentId: EnvironmentId.make("two"), threadId: ThreadId.make(child.id) };
    registry.set(delegatedAtom, new Set([threadKey(ref)]));
  }
  app.start();
  const request = { id: "review", kind: "command", createdAt: SHELL_NOW };
  const review = (parentReviewStatus: string) => {
    const pendingRuntimeRequest = { ...request, parentReviewStatus };
    if (target === "parent") publish("one", { ...parent, pendingRuntimeRequest });
    else if (target === "child") publish("one", parent, { ...child, pendingRuntimeRequest });
    else {
      publish("two", {
        ...parent,
        id: child.id,
        delegatedFrom: { environmentId: "one", threadId: parent.id },
        pendingRuntimeRequest,
      });
    }
  };
  review("reviewing");
  if (target !== "parent") registry.set(requestsAtom("one"), new Map([[parent.id, "approval"]]));
  expect(state.badge).toHaveBeenLastCalledWith(0);
  expect(TestNotification.sent).toHaveLength(0);
  expect(state.sound).not.toHaveBeenCalled();
  review("escalated");
  review("escalated");
  expect(TestNotification.sent.map((n) => n.title)).toEqual(["Approval needed"]);
  expect(state.sound).toHaveBeenCalledTimes(1);
  expect(state.badge).toHaveBeenLastCalledWith(1);
});

it("never includes a pending release in a batch with an immediate completion", async () => {
  await using app = setup();
  using _timers = fakeTimers();
  const held = { ...done, id: "held", lastVisitedAt: DateTime.makeUnsafe("2026-09-13T06:59:00Z") };
  publish("one", parent, { ...held, pendingDelegatedWake: true });
  app.start();
  publish("one", done, held);
  expect(state.badge.mock.calls).toEqual([[0], [1]]);
  vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS);
  expect(state.badge.mock.calls).toEqual([[0], [1], [2]]);
});

it("keeps a sibling's user-only input and approval visible during review", async () => {
  await using app = setup();
  app.start();
  const request = { id: "review", kind: "command", createdAt: SHELL_NOW };
  const reviewing = {
    ...child,
    pendingRuntimeRequest: { ...request, parentReviewStatus: "reviewing" },
  };
  const sibling = { ...child, id: "sibling" };
  publish("one", parent, reviewing);
  registry.set(requestsAtom("one"), new Map([[parent.id, "approval"]]));
  publish("one", parent, reviewing, {
    ...sibling,
    pendingRuntimeRequest: { ...request, id: "input", kind: "user_input", userOnly: true },
  });
  expect(state.badge).toHaveBeenLastCalledWith(1);
  publish("one", parent, reviewing, {
    ...sibling,
    pendingRuntimeRequest: { ...request, id: "manual" },
  });
  expect(TestNotification.sent.map((n) => n.title)).toEqual(["Input needed", "Approval needed"]);
  publish("one", parent, reviewing);
  expect(state.badge).toHaveBeenLastCalledWith(0);
});

it("tracks child history while disabled and only presents new completions and failures", async () => {
  await using app = setup();
  using _timers = fakeTimers();
  publish("one", parent, child);
  app.start();
  const finished = {
    ...child,
    status: "completed",
    latestRunCompletedAt: SHELL_NOW,
    latestRunBackgroundWake: true,
  };
  publish("one", parent, finished);
  state.subagentCompletion = true;
  app.changeSettings();
  vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS);
  publish("one", parent, { ...finished, latestRunBackgroundWake: false });
  for (const kind of ["command", "user_input"]) {
    const asking = { ...child, pendingRuntimeRequest: { id: kind, kind, createdAt: SHELL_NOW } };
    publish("one", parent, asking);
  }
  const limited = { ...child, status: "failed", lastErrorClass: "usage_limit" };
  publish("one", parent, limited);
  expect(TestNotification.sent).toHaveLength(0);
  publish("one", parent, child);
  publish("one", parent, {
    ...finished,
    latestRunBackgroundWake: false,
    latestRunCompletedAt: DateTime.makeUnsafe("2026-09-13T07:05:00Z"),
  });
  const notification = TestNotification.sent[0]!;
  expect(notification.title).toBe("Subagent completed");
  expect(notification.options.body).toBe("Parent · Child");
  notification.dispatchEvent(new Event("click"));
  expect(notification.close).toHaveBeenCalled();
  const route = {
    to: "/$environmentId/$threadId",
    params: { environmentId: "one", threadId: "child" },
  };
  expect(state.navigate).toHaveBeenCalledWith(route);
  state.inApp = true;
  focused = true;
  app.changeSettings();
  state.toast.mockReturnValueOnce("failure");
  publish("one", { ...child, status: "failed" });
  const toast = state.toast.mock.calls[0]![0];
  expect(toast).toMatchObject({ title: "Subagent failed", description: "Child" });
  toast.actionProps.onClick();
  expect(state.closeToast).toHaveBeenCalledWith("failure");
  expect(state.navigate).toHaveBeenLastCalledWith(route);
  expect(state.badge.mock.calls).toEqual([[0]]);
});

it("retains unread badges on focus and dismisses only the opened thread", async () => {
  await using app = setup();
  state.inApp = true;
  app.start();
  publish("one", done);
  publish("two", done);
  expect(state.badge.mock.calls).toEqual([[0], [1], [2]]);
  focused = true;
  window.dispatchEvent(new Event("focus"));
  expect(state.badge).toHaveBeenLastCalledWith(2);
  app.openThread("one", parent.id);
  expect(TestNotification.sent[0]!.close).toHaveBeenCalledOnce();
  expect(TestNotification.sent[1]!.close).not.toHaveBeenCalled();
  expect(state.badge).toHaveBeenLastCalledWith(1);
  app.openThread("two", parent.id);
  expect(TestNotification.sent[1]!.close).toHaveBeenCalledOnce();
  expect(state.badge).toHaveBeenLastCalledWith(0);
});

it("counts a null-visit session completion and respects server and local mark-unread", async () => {
  await using app = setup();
  app.openThread("one", parent.id);
  app.start();
  publish("one", done);
  expect(state.badge).toHaveBeenLastCalledWith(1);
  const read = { ...done, lastVisitedAt: SHELL_NOW };
  publish("one", read);
  expect(state.badge).toHaveBeenLastCalledWith(1);
  focused = true;
  window.dispatchEvent(new Event("focus"));
  expect(state.badge).toHaveBeenLastCalledWith(0);
  const unread = { ...done, lastVisitedAt: DateTime.makeUnsafe("2026-09-13T06:59:59Z") };
  app.openThread("two", parent.id);
  publish("one", unread);
  expect(state.badge).toHaveBeenLastCalledWith(1);
  const legacyKey = scopedThreadKey({
    environmentId: EnvironmentId.make("two"),
    threadId: ThreadId.make(parent.id),
  });
  const { lastVisitedAt: _omitted, ...legacyDone } = done;
  publish("two", legacyDone);
  useUiStateStore.getState().markThreadVisited(legacyKey, "2026-09-13T07:00:00.000Z");
  app.openThread("one", parent.id);
  expect(state.badge).toHaveBeenLastCalledWith(0);
  useUiStateStore.getState().markThreadUnread(legacyKey, "2026-09-13T07:00:00.000Z");
  expect(state.badge).toHaveBeenLastCalledWith(1);
});

it("keeps an opened plan seen after server acknowledgement and honors a visit rewind", async () => {
  await using app = setup();
  const plan = { ...done, interactionMode: "plan", hasActionableProposedPlan: true };
  publish("one", plan);
  app.start();
  focused = true;
  app.openThread("one", parent.id);
  app.openThread("two", parent.id);
  publish("one", { ...plan, lastVisitedAt: SHELL_NOW });
  expect(state.badge.mock.calls).toEqual([[1], [0]]);
  publish("one", plan);
  expect(state.badge).toHaveBeenLastCalledWith(1);
});

it("uses the controller title across nested linked agents and ignores side chats", async () => {
  await using app = setup();
  state.subagentCompletion = true;
  const linked = {
    ...parent,
    id: "remote",
    title: "Remote",
    delegatedFrom: { environmentId: "one", threadId: child.id },
  };
  const side = {
    ...child,
    id: "side",
    lineage: { ...child.lineage, relationshipToParent: null, sideChat: true },
  };
  registry.set(
    delegatedAtom,
    new Set([
      threadKey({
        environmentId: EnvironmentId.make("two"),
        threadId: ThreadId.make(linked.id),
      }),
    ]),
  );
  publish("one", parent, child, side);
  publish("two", linked);
  app.start();
  publish("one", parent, child, { ...side, status: "failed" });
  publish("two", { ...linked, status: "failed" });
  expect(TestNotification.sent.map((n) => [n.title, n.options.body])).toEqual([
    ["Subagent failed", "Parent · Remote"],
  ]);
  expect(state.badge.mock.calls).toEqual([[0]]);
});

it("avoids badge flicker on focused completion and deduplicates streaming updates", async () => {
  await using app = setup();
  focused = true;
  app.start();
  app.openThread("one", parent.id);
  publish("one", done);
  focused = false;
  window.dispatchEvent(new Event("blur"));
  expect(state.badge.mock.calls).toEqual([[0]]);
  focused = true;
  state.shells.set("one", shell({ hasPendingApprovals: true }));
  state.shells.set("one", shell({ hasPendingUserInput: true }));
  for (let i = 0; i < 4; i++) publish("two", { ...parent, itemCount: i });
  expect(state.badge.mock.calls).toEqual([[0], [1]]);
});

it("does not notify or badge when a thread is opened and left during its completion grace", async () => {
  await using app = setup();
  using _timers = fakeTimers();
  state.mode = "notifications-and-sound";
  state.inApp = true;
  app.start();
  publish("one", { ...done, pendingDelegatedWake: true });
  publish("one", done);
  expect(state.badge).toHaveBeenLastCalledWith(0);

  vi.advanceTimersByTime(2_000);
  focused = true;
  app.openThread("one", parent.id);
  vi.advanceTimersByTime(1_000);
  app.openThread("two", parent.id);
  focused = false;
  window.dispatchEvent(new Event("blur"));

  vi.advanceTimersByTime(RELEASED_COMPLETION_GRACE_MS);
  expect(TestNotification.sent).toHaveLength(0);
  expect(state.toast).not.toHaveBeenCalled();
  expect(state.sound).not.toHaveBeenCalled();
  expect(state.badge).toHaveBeenLastCalledWith(0);
});
