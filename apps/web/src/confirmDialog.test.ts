import { beforeEach, describe, expect, it } from "vite-plus/test";

import {
  completeConfirmDialogClose,
  readConfirmDialogState,
  requestConfirmDialog,
  resetConfirmDialogForTests,
  respondToConfirmDialog,
  setConfirmDialogChoice,
  subscribeConfirmDialogHost,
} from "./confirmDialog";

const mountHost = () => subscribeConfirmDialogHost(() => {});

function requireConfirmation(confirmation: Promise<boolean> | undefined): Promise<boolean> {
  if (!confirmation) {
    throw new Error("Expected a registered confirmation host.");
  }
  return confirmation;
}

describe("confirm dialog coordinator", () => {
  beforeEach(() => {
    resetConfirmDialogForTests();
  });

  it("serializes concurrent confirmations", async () => {
    const unregister = mountHost();
    const first = requireConfirmation(
      requestConfirmDialog("Delete the project?", { initialFocus: "confirm" }),
    );
    const second = requireConfirmation(requestConfirmDialog("Delete the worktree too?"));

    respondToConfirmDialog(false);
    await expect(first).resolves.toBe(false);
    expect(readConfirmDialogState()).toEqual({
      status: "closing",
      message: "Delete the project?",
      variant: "default",
      initialFocus: "confirm",
      choices: [],
      checked: [],
    });

    completeConfirmDialogClose();
    expect(readConfirmDialogState()).toEqual({
      status: "confirming",
      message: "Delete the worktree too?",
      variant: "default",
      initialFocus: undefined,
      choices: [],
      checked: [],
    });

    respondToConfirmDialog(true);
    await expect(second).resolves.toBe(true);
    completeConfirmDialogClose();
    expect(readConfirmDialogState()).toEqual({ status: "idle" });
    unregister();
  });

  it("cancels active and queued confirmations if the last host unmounts", async () => {
    const unregister = mountHost();
    const active = requireConfirmation(requestConfirmDialog("Delete the thread?"));
    const queued = requireConfirmation(requestConfirmDialog("Delete the worktree too?"));

    unregister();

    await expect(Promise.all([active, queued])).resolves.toEqual([false, false]);
    expect(readConfirmDialogState()).toEqual({ status: "idle" });
  });

  it("has no host until one subscribes", () => {
    expect(requestConfirmDialog("Continue?")).toBeUndefined();
    const unsubscribe = mountHost();
    expect(requestConfirmDialog("Continue?")).toBeDefined();
    unsubscribe();
    expect(requestConfirmDialog("Continue?")).toBeUndefined();
  });

  it("ignores responses after the active dialog has been closed", () => {
    const unregister = mountHost();
    const confirmation = requireConfirmation(requestConfirmDialog("Continue?"));

    respondToConfirmDialog(true);
    respondToConfirmDialog(false);
    completeConfirmDialogClose();

    expect(readConfirmDialogState()).toEqual({ status: "idle" });
    unregister();
    return expect(confirmation).resolves.toBe(true);
  });

  it("initializes choice checked state from defaultChecked for active and queued dialogs", async () => {
    const unregister = mountHost();
    const toggled: boolean[] = [];
    const first = requireConfirmation(
      requestConfirmDialog("Delete first?", {
        choices: [
          {
            label: "Also delete delegated conversations",
            defaultChecked: true,
            onChange: (checked) => toggled.push(checked),
          },
          {
            label: "Also delete folder",
            onChange: () => {},
          },
        ],
      }),
    );
    const second = requireConfirmation(
      requestConfirmDialog("Delete second?", {
        choices: [
          {
            label: "Also delete delegated conversations",
            defaultChecked: true,
            onChange: () => {},
          },
        ],
      }),
    );

    const firstState = readConfirmDialogState();
    expect(firstState.status).toBe("confirming");
    if (firstState.status === "confirming") {
      expect(firstState.checked).toEqual([true, false]);
    }

    setConfirmDialogChoice(0, false);
    expect(toggled).toEqual([false]);
    const toggledState = readConfirmDialogState();
    expect(toggledState.status).toBe("confirming");
    if (toggledState.status === "confirming") {
      expect(toggledState.checked).toEqual([false, false]);
    }

    respondToConfirmDialog(true);
    await expect(first).resolves.toBe(true);
    completeConfirmDialogClose();

    const secondState = readConfirmDialogState();
    expect(secondState.status).toBe("confirming");
    if (secondState.status === "confirming") {
      expect(secondState.checked).toEqual([true]);
    }

    respondToConfirmDialog(false);
    await expect(second).resolves.toBe(false);
    completeConfirmDialogClose();
    unregister();
  });
});
