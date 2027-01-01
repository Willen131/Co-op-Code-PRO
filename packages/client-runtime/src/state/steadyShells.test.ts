import {
  EnvironmentId,
  type OrchestrationV2ShellSnapshot,
  RuntimeRequestId,
  ThreadId,
} from "@coop-code/contracts";
import * as Option from "effect/Option";
import { AsyncResult, Atom, AtomRegistry } from "effect/reactivity";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import {
  AVAILABLE_CONNECTION_STATE,
  PrimaryConnectionTarget,
  type SupervisorConnectionState,
} from "../connection/model.ts";
import type { EnvironmentCatalogState } from "./connections.ts";
import { v2ShellSnapshot, v2ThreadShell } from "./orchestrationV2TestFixtures.ts";
import { EMPTY_SHELL_STATE, type EnvironmentShellState } from "./shell.ts";
import {
  createSteadyShellAtoms,
  EMPTY_STEADY_SHELLS_STATE,
  stepSteadyShells,
  SYNCING_SHOW_DELAY_MS,
  type SteadyShellInput,
  type SteadyShellSignals,
  type SteadyShellsState,
} from "./steadyShells.ts";

const A = EnvironmentId.make("a");
const B = EnvironmentId.make("b");
const C = EnvironmentId.make("c");
const WINDOW = 3_000;
const TRAILING = 5_000;

const snapshot = (snapshotSequence: number): OrchestrationV2ShellSnapshot => ({
  ...v2ShellSnapshot,
  snapshotSequence,
});
type Thread = OrchestrationV2ShellSnapshot["threads"][number];
const thread = (id: string, title = id): Thread => ({
  ...v2ThreadShell,
  id: ThreadId.make(id),
  title,
});
const rows = (snapshotSequence: number, threads: ReadonlyArray<Thread>) => ({
  ...snapshot(snapshotSequence),
  threads,
});
const asking = (row: Thread): Thread => ({
  ...row,
  pendingRuntimeRequest: {
    id: RuntimeRequestId.make(`request-${row.id}`),
    kind: "permission",
    createdAt: v2ThreadShell.updatedAt,
  },
});
const subagent = (id: string, parent: string): Thread => ({
  ...thread(id),
  activityRunStatus: "running",
  lineage: {
    rootThreadId: ThreadId.make(parent),
    parentThreadId: ThreadId.make(parent),
    relationshipToParent: "subagent",
  },
});
type Phase = "connecting" | "synchronizing" | "disconnected" | "offline" | "live";
const shell = (
  environmentId: EnvironmentId,
  value: OrchestrationV2ShellSnapshot | null,
  phase: Phase,
  generation = 0,
  rowActions = 0,
  confirmedResumes = 0,
): SteadyShellInput => ({
  environmentId,
  snapshot: value,
  serverSequence: value?.snapshotSequence ?? null,
  status: phase === "live" ? "live" : phase === "synchronizing" ? "synchronizing" : "cached",
  generation,
  active: phase !== "disconnected" && phase !== "offline",
  retryAt: null,
  rowActions,
  confirmedResumes,
});
const shown = (state: SteadyShellsState, environmentId: EnvironmentId) =>
  state.shells.get(environmentId)?.shown;
const signals = (foreground = 0, requests = 0, onScreen = true): SteadyShellSignals => ({
  foreground,
  requests,
  onScreen,
});

describe("stepSteadyShells", () => {
  it("shows cached rows at once and holds server rows until the environment is synchronized", () => {
    const cached = snapshot(7);
    const withLinks = { ...cached };
    const fromServer = snapshot(9);
    let state = stepSteadyShells(EMPTY_STEADY_SHELLS_STATE, [shell(A, cached, "connecting")], 0);
    expect(shown(state, A)).toBe(cached);

    state = stepSteadyShells(state, [shell(A, withLinks, "connecting")], 10);
    expect(shown(state, A)).toBe(withLinks);

    state = stepSteadyShells(state, [shell(A, fromServer, "synchronizing")], 20);
    expect(shown(state, A)).toBe(withLinks);

    state = stepSteadyShells(state, [shell(A, fromServer, "live")], 30);
    expect(shown(state, A)).toBe(fromServer);
    expect(state.releaseAt).toBeNull();
  });

  it("holds changed late rows until the trailing update while passing asksUser through immediately", () => {
    const [cachedA, liveA] = [snapshot(1), snapshot(3)];
    const [kept, seen, changed, removed] = [
      thread("kept"),
      thread("seen"),
      thread("changed"),
      thread("removed"),
    ];
    const [renamed, added] = [thread("changed", "Renamed"), thread("added")];
    const opened: Thread = { ...seen, opens: { openedAt: 1, score: 1, picks: [] } };
    const asks = asking(thread("asking"));
    const cachedB = rows(2, [kept, seen, changed, removed]);
    const liveB = rows(4, [kept, opened, renamed, added, asks]);
    const [cachedC, liveC] = [snapshot(6), snapshot(7)];
    const c = shell(C, cachedC, "connecting");
    let state = stepSteadyShells(
      EMPTY_STEADY_SHELLS_STATE,
      [shell(A, cachedA, "connecting"), shell(B, cachedB, "connecting"), c],
      0,
    );
    const waiting = [shell(A, liveA, "live"), shell(B, cachedB, "connecting"), c];
    state = stepSteadyShells(state, waiting, 500);
    expect(stepSteadyShells(state, waiting, 500 + WINDOW - 1)).toBe(state);

    state = stepSteadyShells(state, waiting, 500 + WINDOW);
    expect(shown(state, A)).toBe(liveA);
    expect(shown(state, B)).toBe(cachedB);
    expect(state.trailingAt).toBe(500 + WINDOW + TRAILING);

    const a = shell(A, liveA, "live");
    state = stepSteadyShells(state, [a, shell(B, liveB, "live"), c], 5_000);
    expect(shown(state, B)?.threads).toEqual([kept, opened, changed, asks]);

    state = stepSteadyShells(state, [a, shell(B, liveB, "live"), c], 500 + WINDOW + TRAILING);
    expect(shown(state, B)).toBe(liveB);
    expect(state.trailingAt).toBeNull();
    state = stepSteadyShells(
      state,
      [a, shell(B, liveB, "live"), shell(C, liveC, "live", 1)],
      10_000,
    );
    expect(shown(state, C)).toBe(liveC);
  });

  it("passes urgent requests and subagent request parents through while waiting", () => {
    const [x, y, z] = [thread("x"), thread("y"), thread("z")];
    const [cachedB, cachedC] = [rows(2, [thread("b")]), rows(3, [thread("c")])];
    let state = stepSteadyShells(
      EMPTY_STEADY_SHELLS_STATE,
      [shell(A, rows(1, [x, y]), "live"), shell(B, cachedB, "live"), shell(C, cachedC, "live")],
      0,
    );
    const middle = subagent("middle", "x");
    const grandchild = asking(subagent("grandchild", "middle"));
    const liveA = rows(4, [asking(x), z, middle, grandchild]);
    const a = shell(A, liveA, "live", 0, 0, 1);
    const c = shell(C, rows(5, [asking(thread("c"))]), "synchronizing");
    state = stepSteadyShells(state, [a, shell(B, cachedB, "live"), c], 1_000, signals(1));
    expect(shown(state, A)?.threads).toEqual([asking(x), middle, grandchild]);
    expect(shown(state, C)).toBe(cachedC);
  });
});

describe("createSteadyShellAtoms", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(0);
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("releases waiting snapshots on timer and delays syncing indicator by SYNCING_SHOW_DELAY_MS", () => {
    const entry = (environmentId: EnvironmentId) => ({
      target: new PrimaryConnectionTarget({
        environmentId,
        label: environmentId,
        httpBaseUrl: "https://example.test",
        wsBaseUrl: "wss://example.test",
      }),
      enabled: true,
      profile: Option.none(),
    });
    const catalogAtom = Atom.make<EnvironmentCatalogState>({
      isReady: true,
      entries: new Map([
        [A, entry(A)],
        [B, entry(B)],
      ]),
    });
    const snapA = Atom.make<OrchestrationV2ShellSnapshot | null>(snapshot(1));
    const snapB = Atom.make<OrchestrationV2ShellSnapshot | null>(snapshot(2));
    const shellA = Atom.make<EnvironmentShellState>({ ...EMPTY_SHELL_STATE, status: "cached" });
    const shellB = Atom.make<EnvironmentShellState>({ ...EMPTY_SHELL_STATE, status: "cached" });
    const connA = Atom.make(
      AsyncResult.success<SupervisorConnectionState>({
        ...AVAILABLE_CONNECTION_STATE,
        phase: "connecting",
      }),
    );
    const connB = Atom.make(
      AsyncResult.success<SupervisorConnectionState>({
        ...AVAILABLE_CONNECTION_STATE,
        phase: "connecting",
      }),
    );
    const atoms = createSteadyShellAtoms({
      catalogValueAtom: catalogAtom,
      snapshotAtom: (id) => (id === A ? snapA : snapB),
      shellStateAtom: (id) => (id === A ? shellA : shellB),
      rowActionsAtom: () => Atom.make(0),
      connectionStateAtom: (id) => (id === A ? connA : connB),
      serverConfigValueAtom: () => Atom.make(null),
    });
    const registry = AtomRegistry.make();
    const unmountSnap = registry.mount(atoms.snapshotAtom(A));
    const unmountSync = registry.mount(atoms.syncingEnvironmentIdsAtom);
    try {
      expect(registry.get(atoms.syncingEnvironmentIdsAtom).size).toBe(0);
      vi.advanceTimersByTime(SYNCING_SHOW_DELAY_MS);
      expect(registry.get(atoms.syncingEnvironmentIdsAtom).has(A)).toBe(true);

      const liveA = snapshot(10);
      registry.set(snapA, liveA);
      registry.set(shellA, { ...EMPTY_SHELL_STATE, status: "live", snapshot: Option.some(liveA) });
      registry.set(
        connA,
        AsyncResult.success({ ...AVAILABLE_CONNECTION_STATE, phase: "connected" }),
      );
      expect(registry.get(atoms.snapshotAtom(A))).not.toBe(liveA);

      vi.advanceTimersByTime(WINDOW);
      expect(registry.get(atoms.snapshotAtom(A))).toBe(liveA);
    } finally {
      unmountSnap();
      unmountSync();
      registry.dispose();
    }
  });
});
