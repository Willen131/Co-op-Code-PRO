import { scopeThreadRef, scopedThreadKey } from "@coop-code/client-runtime/environment";
import { EnvironmentId, RunId, ThreadId, TurnItemId } from "@coop-code/contracts";
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { useDiffPanelStore } from "../../diffPanelStore";
import { selectThreadRightPanelState, useRightPanelStore } from "../../rightPanelStore";
import { addDiffSurface, type AddDiffSurfaceInput } from "./useRightPanelActions";

const THREAD_A = scopeThreadRef(EnvironmentId.make("env-1"), ThreadId.make("thread-a"));
const THREAD_B = scopeThreadRef(EnvironmentId.make("env-1"), ThreadId.make("thread-b"));
const THREAD_C = scopeThreadRef(EnvironmentId.make("env-1"), ThreadId.make("thread-c"));
const THREAD_A_ENV_2 = scopeThreadRef(EnvironmentId.make("env-2"), ThreadId.make("thread-a"));

function makeInput(overrides: Partial<AddDiffSurfaceInput> = {}): AddDiffSurfaceInput {
  return {
    activeThreadRef: THREAD_A,
    isServerThread: true,
    isGitRepo: true,
    onDiffPanelOpen: undefined,
    ...overrides,
  };
}

describe("addDiffSurface", () => {
  beforeEach(() => {
    useDiffPanelStore.setState({
      byThreadKey: {},
      branchBaseRefByThreadKey: {},
    });
    useRightPanelStore.setState({
      byThreadKey: {},
      threadPanelVisibilityByThreadKey: {},
      userActionRevisionByThreadKey: {},
      closeRevisionByThreadKey: {},
    });
  });

  it("initializes branch gitScope when the active thread has no stored selection", () => {
    const onDiffPanelOpen = vi.fn();

    addDiffSurface(makeInput({ activeThreadRef: THREAD_A, onDiffPanelOpen }));

    expect(useDiffPanelStore.getState().byThreadKey[scopedThreadKey(THREAD_A)]).toEqual({
      kind: "branch",
      baseRef: null,
    });
    expect(
      selectThreadRightPanelState(useRightPanelStore.getState().byThreadKey, THREAD_A),
    ).toMatchObject({
      isOpen: true,
      activeSurfaceId: "diff",
    });
    expect(onDiffPanelOpen).toHaveBeenCalledTimes(1);
  });

  it("preserves existing unstaged, branch, and commit gitScope selections", () => {
    const diffStore = useDiffPanelStore.getState();
    diffStore.selectGitScope(THREAD_A, "unstaged");
    diffStore.selectBranchBaseRef(THREAD_B, "origin/release");
    diffStore.selectBranchBaseRef(THREAD_C, "origin/main");
    diffStore.selectCommit(THREAD_C, "abc1234");

    const beforeA = useDiffPanelStore.getState().byThreadKey[scopedThreadKey(THREAD_A)];
    const beforeB = useDiffPanelStore.getState().byThreadKey[scopedThreadKey(THREAD_B)];
    const beforeC = useDiffPanelStore.getState().byThreadKey[scopedThreadKey(THREAD_C)];

    const onDiffPanelOpen = vi.fn();
    addDiffSurface(makeInput({ activeThreadRef: THREAD_A, onDiffPanelOpen }));
    addDiffSurface(makeInput({ activeThreadRef: THREAD_B, onDiffPanelOpen }));
    addDiffSurface(makeInput({ activeThreadRef: THREAD_C, onDiffPanelOpen }));

    const afterByThreadKey = useDiffPanelStore.getState().byThreadKey;
    expect(afterByThreadKey[scopedThreadKey(THREAD_A)]).toBe(beforeA);
    expect(afterByThreadKey[scopedThreadKey(THREAD_A)]).toEqual({ kind: "unstaged" });
    expect(afterByThreadKey[scopedThreadKey(THREAD_B)]).toBe(beforeB);
    expect(afterByThreadKey[scopedThreadKey(THREAD_B)]).toEqual({
      kind: "branch",
      baseRef: "origin/release",
    });
    expect(afterByThreadKey[scopedThreadKey(THREAD_C)]).toBe(beforeC);
    expect(afterByThreadKey[scopedThreadKey(THREAD_C)]).toEqual({
      kind: "commit",
      sha: "abc1234",
      baseRef: "origin/main",
    });
    expect(onDiffPanelOpen).toHaveBeenCalledTimes(3);
  });

  it("resets non-gitScope and blank-sha commit selections to branch while keeping remembered baseRef", () => {
    const diffStore = useDiffPanelStore.getState();
    diffStore.selectBranchBaseRef(THREAD_A, "origin/main");
    diffStore.selectTurn(THREAD_A, RunId.make("run-1"), "src/app.ts");
    diffStore.selectBranchBaseRef(THREAD_B, "origin/dev");
    diffStore.selectToolCall(THREAD_B, {
      threadId: THREAD_B.threadId,
      itemId: TurnItemId.make("item-1"),
      revision: "rev-1",
    });
    diffStore.selectBranchBaseRef(THREAD_C, "origin/release");
    diffStore.selectCommit(THREAD_C, "   ");

    addDiffSurface(makeInput({ activeThreadRef: THREAD_A }));
    addDiffSurface(makeInput({ activeThreadRef: THREAD_B }));
    addDiffSurface(makeInput({ activeThreadRef: THREAD_C }));

    const afterByThreadKey = useDiffPanelStore.getState().byThreadKey;
    expect(afterByThreadKey[scopedThreadKey(THREAD_A)]).toEqual({
      kind: "branch",
      baseRef: "origin/main",
    });
    expect(afterByThreadKey[scopedThreadKey(THREAD_B)]).toEqual({
      kind: "branch",
      baseRef: "origin/dev",
    });
    expect(afterByThreadKey[scopedThreadKey(THREAD_C)]).toEqual({
      kind: "branch",
      baseRef: "origin/release",
    });
  });

  it("isolates gitScope initialization and preservation across threads and environments", () => {
    const diffStore = useDiffPanelStore.getState();
    diffStore.selectGitScope(THREAD_A, "unstaged");
    diffStore.selectBranchBaseRef(THREAD_A_ENV_2, "origin/release");
    diffStore.selectTurn(THREAD_C, RunId.make("run-2"));

    addDiffSurface(makeInput({ activeThreadRef: THREAD_B }));

    let byThreadKey = useDiffPanelStore.getState().byThreadKey;
    expect(byThreadKey[scopedThreadKey(THREAD_A)]).toEqual({ kind: "unstaged" });
    expect(byThreadKey[scopedThreadKey(THREAD_B)]).toEqual({ kind: "branch", baseRef: null });
    expect(byThreadKey[scopedThreadKey(THREAD_A_ENV_2)]).toEqual({
      kind: "branch",
      baseRef: "origin/release",
    });
    expect(byThreadKey[scopedThreadKey(THREAD_C)]).toMatchObject({
      kind: "turn",
      turnId: RunId.make("run-2"),
    });
    expect(
      selectThreadRightPanelState(useRightPanelStore.getState().byThreadKey, THREAD_A).isOpen,
    ).toBe(false);
    expect(
      selectThreadRightPanelState(useRightPanelStore.getState().byThreadKey, THREAD_B),
    ).toMatchObject({ isOpen: true, activeSurfaceId: "diff" });

    addDiffSurface(makeInput({ activeThreadRef: THREAD_A }));
    addDiffSurface(makeInput({ activeThreadRef: THREAD_A_ENV_2 }));
    addDiffSurface(makeInput({ activeThreadRef: THREAD_C }));

    byThreadKey = useDiffPanelStore.getState().byThreadKey;
    expect(byThreadKey[scopedThreadKey(THREAD_A)]).toEqual({ kind: "unstaged" });
    expect(byThreadKey[scopedThreadKey(THREAD_B)]).toEqual({ kind: "branch", baseRef: null });
    expect(byThreadKey[scopedThreadKey(THREAD_A_ENV_2)]).toEqual({
      kind: "branch",
      baseRef: "origin/release",
    });
    expect(byThreadKey[scopedThreadKey(THREAD_C)]).toEqual({ kind: "branch", baseRef: null });
  });

  it("does nothing when thread ref, server thread, or git repo guards fail", () => {
    const diffStore = useDiffPanelStore.getState();
    diffStore.selectGitScope(THREAD_A, "unstaged");
    const onDiffPanelOpen = vi.fn();

    addDiffSurface(makeInput({ activeThreadRef: null, onDiffPanelOpen }));
    addDiffSurface(
      makeInput({ activeThreadRef: THREAD_B, isServerThread: false, onDiffPanelOpen }),
    );
    addDiffSurface(makeInput({ activeThreadRef: THREAD_B, isGitRepo: false, onDiffPanelOpen }));

    expect(useDiffPanelStore.getState().byThreadKey[scopedThreadKey(THREAD_A)]).toEqual({
      kind: "unstaged",
    });
    expect(useDiffPanelStore.getState().byThreadKey[scopedThreadKey(THREAD_B)]).toBeUndefined();
    expect(useRightPanelStore.getState().byThreadKey).toEqual({});
    expect(onDiffPanelOpen).not.toHaveBeenCalled();
  });
});
