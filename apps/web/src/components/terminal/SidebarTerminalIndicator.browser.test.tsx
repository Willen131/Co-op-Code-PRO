import { scopeThreadRef } from "@coop-code/client-runtime/environment";
import {
  EnvironmentId,
  ThreadId,
  type ScopedThreadRef,
  type TerminalActivity,
  type TerminalSummary,
} from "@coop-code/contracts";
import { AsyncResult, Atom } from "effect/reactivity";
import { describe, expect, it, vi } from "vite-plus/test";
import { act, render } from "../../../test/render";
import { AppAtomRegistryProvider, appAtomRegistry } from "../../rpc/atomRegistry";
import { useTerminalUiStateStore } from "../../terminalUiStateStore";
import { useThreadTerminalActivitySummary } from "../../state/terminalSessions";
import { SidebarTerminalIndicator } from "./SidebarTerminalIndicator";

const revealCalls = vi.hoisted(
  () => [] as Array<{ environmentId: string; threadId: string; terminalId: string }>,
);
const metadataByEnv = vi.hoisted(
  () => new Map<string, Atom.Writable<AsyncResult.AsyncResult<ReadonlyArray<TerminalSummary>>>>(),
);

vi.mock("../../lib/revealThreadTerminal", () => ({
  revealThreadTerminal: (
    threadRef: { environmentId: string; threadId: string },
    terminalId: string,
  ) => {
    revealCalls.push({ ...threadRef, terminalId });
  },
}));

vi.mock("../../state/terminal", async () => {
  const { AsyncResult, Atom } = await import("effect/reactivity");
  return {
    terminalEnvironment: {
      metadata: ({ environmentId }: { environmentId: string }) => {
        let atom = metadataByEnv.get(environmentId);
        if (!atom) {
          atom = Atom.make<AsyncResult.AsyncResult<ReadonlyArray<TerminalSummary>>>(
            AsyncResult.success([]),
          );
          metadataByEnv.set(environmentId, atom);
        }
        return atom;
      },
    },
  };
});

vi.mock("../../state/session", () => ({
  useEnvironmentScope: () => true,
  readEnvironmentScope: () => true,
  sessionHasScope: () => true,
  environmentSession: { sessionStateAtom: () => Atom.make(AsyncResult.success({})) },
}));

function makeSummary(
  threadId: ThreadId,
  terminalId: string,
  overrides: Partial<TerminalSummary> = {},
): TerminalSummary {
  return {
    threadId,
    terminalId,
    cwd: "/repo",
    worktreePath: null,
    status: "running",
    pid: 100,
    exitCode: null,
    exitSignal: null,
    hasRunningSubprocess: false,
    label: terminalId,
    updatedAt: "2026-09-04T00:00:05.000Z",
    ...overrides,
  };
}

function setEnvTerminals(environmentId: EnvironmentId, terminals: ReadonlyArray<TerminalSummary>) {
  let atom = metadataByEnv.get(environmentId);
  if (!atom) {
    atom = Atom.make<AsyncResult.AsyncResult<ReadonlyArray<TerminalSummary>>>(
      AsyncResult.success(terminals),
    );
    metadataByEnv.set(environmentId, atom);
  }
  appAtomRegistry.set(atom, AsyncResult.success(terminals));
}

function resetIndicatorFixture() {
  revealCalls.length = 0;
  metadataByEnv.clear();
  useTerminalUiStateStore.setState(useTerminalUiStateStore.getInitialState());
}

function ConnectedIndicator({
  threadRef,
  onThreadActivate,
}: {
  threadRef: ScopedThreadRef;
  onThreadActivate: (thread: ScopedThreadRef) => void;
}) {
  const summary = useThreadTerminalActivitySummary(threadRef);
  return (
    <SidebarTerminalIndicator
      threadRef={threadRef}
      summary={summary}
      onThreadActivate={onThreadActivate}
    />
  );
}

describe("SidebarTerminalIndicator", () => {
  it("keeps an acknowledged activity hidden across resubscription and shows a new revision in the same second", async () => {
    resetIndicatorFixture();
    const environmentId = EnvironmentId.make("env-acknowledged");
    const threadId = ThreadId.make("thread");
    const threadRef = scopeThreadRef(environmentId, threadId);
    const terminal = makeSummary(threadId, "term", {
      activity: "completed",
      activityRevision: "session/1",
    });
    setEnvTerminals(environmentId, [terminal]);
    await using screen = await render(
      <AppAtomRegistryProvider>
        <ConnectedIndicator threadRef={threadRef} onThreadActivate={() => {}} />
      </AppAtomRegistryProvider>,
    );
    const button = () => screen.container.querySelector('[data-terminal-target="term"]');
    expect(button()?.getAttribute("data-terminal-activity")).toBe("completed");
    await act(() => {
      useTerminalUiStateStore
        .getState()
        .acknowledgeTerminalActivity(
          threadRef,
          "term",
          "completed",
          terminal.updatedAt,
          terminal.activityRevision,
        );
    });
    expect(button()).toBeNull();
    const restored = { ...terminal, updatedAt: "2026-09-04T00:01:05.000Z" };
    await act(() => setEnvTerminals(environmentId, [restored]));
    expect(button()).toBeNull();
    await act(() =>
      setEnvTerminals(environmentId, [{ ...restored, activityRevision: "session/2" }]),
    );
    expect(button()?.getAttribute("data-terminal-activity")).toBe("completed");
  });

  it("renders all 6 activities, prioritizes action states, and hides when idle", async () => {
    resetIndicatorFixture();
    const envA = EnvironmentId.make("env-indicator-a");
    const threadId = ThreadId.make("thread-shared");
    const threadRef = scopeThreadRef(envA, threadId);
    const onActivate = vi.fn();

    setEnvTerminals(envA, [makeSummary(threadId, "term-1")]);
    await using screen = await render(
      <AppAtomRegistryProvider>
        <ConnectedIndicator threadRef={threadRef} onThreadActivate={onActivate} />
      </AppAtomRegistryProvider>,
    );
    expect(
      screen.container.querySelector(`[data-testid="sidebar-terminal-status-${threadId}"]`),
    ).toBeNull();

    const activities: ReadonlyArray<TerminalActivity> = [
      "running",
      "approval",
      "authentication",
      "input",
      "completed",
      "failed",
    ];
    for (const activity of activities) {
      await act(() => {
        setEnvTerminals(envA, [
          makeSummary(threadId, "term-1", {
            activity,
            hasRunningSubprocess: activity === "running",
          }),
        ]);
      });
      const button = screen.container.querySelector<HTMLButtonElement>(
        `[data-testid="sidebar-terminal-status-${threadId}"]`,
      );
      expect(button?.dataset.terminalActivity).toBe(activity);
      const icon = button?.querySelector("svg");
      expect(icon?.classList.contains("motion-safe:animate-status-pulse")).toBe(
        activity === "running",
      );
    }

    // Priority: approval outranks running and completed, and click jumps to the approval terminal.
    await act(() => {
      setEnvTerminals(envA, [
        makeSummary(threadId, "term-run", { activity: "running", hasRunningSubprocess: true }),
        makeSummary(threadId, "term-approve", { activity: "approval", hasRunningSubprocess: true }),
      ]);
    });
    const button = screen.container.querySelector<HTMLButtonElement>(
      `[data-testid="sidebar-terminal-status-${threadId}"]`,
    )!;
    expect(button.dataset.terminalActivity).toBe("approval");
    expect(button.dataset.terminalTarget).toBe("term-approve");
    await act(() => {
      button.click();
    });
    expect(revealCalls).toEqual([{ environmentId: envA, threadId, terminalId: "term-approve" }]);
    expect(onActivate).toHaveBeenCalledWith(threadRef);
  });

  it("isolates completion dismissal across environments with matching thread and terminal ids", async () => {
    resetIndicatorFixture();
    const envA = EnvironmentId.make("env-iso-a");
    const envB = EnvironmentId.make("env-iso-b");
    const threadId = ThreadId.make("thread-same");
    const refA = scopeThreadRef(envA, threadId);
    const refB = scopeThreadRef(envB, threadId);
    const ts = "2026-09-04T00:00:05.000Z";

    setEnvTerminals(envA, [
      makeSummary(threadId, "term-1", { activity: "completed", updatedAt: ts }),
    ]);
    setEnvTerminals(envB, [
      makeSummary(threadId, "term-1", { activity: "completed", updatedAt: ts }),
    ]);

    await using screen = await render(
      <AppAtomRegistryProvider>
        <div data-env="a">
          <ConnectedIndicator threadRef={refA} onThreadActivate={() => {}} />
        </div>
        <div data-env="b">
          <ConnectedIndicator threadRef={refB} onThreadActivate={() => {}} />
        </div>
      </AppAtomRegistryProvider>,
    );

    expect(
      screen.container
        .querySelector('[data-env="a"] button')
        ?.getAttribute("data-terminal-activity"),
    ).toBe("completed");
    expect(
      screen.container
        .querySelector('[data-env="b"] button')
        ?.getAttribute("data-terminal-activity"),
    ).toBe("completed");

    await act(() => {
      useTerminalUiStateStore
        .getState()
        .acknowledgeTerminalActivity(refA, "term-1", "completed", ts);
    });

    expect(screen.container.querySelector('[data-env="a"] button')).toBeNull();
    expect(
      screen.container
        .querySelector('[data-env="b"] button')
        ?.getAttribute("data-terminal-activity"),
    ).toBe("completed");
  });
});
