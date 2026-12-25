import { EnvironmentId, RunId, RuntimeRequestId } from "@coop-code/contracts";
import { expect, it } from "vite-plus/test";
import {
  presentThreadShell,
  shellRuntime,
  threadRuntimeCanArchive,
  threadRuntimeIsActive,
} from "./models.ts";
import { v2Now, v2ThreadShell } from "./orchestrationV2TestFixtures.ts";

it("holds a delegated wake at idle without hiding failures or active runs", () => {
  const parked = { ...v2ThreadShell, pendingDelegatedWake: true };
  expect(shellRuntime(parked)?.status).toBe("idle");
  const completed = {
    ...parked,
    latestRunId: RunId.make("run"),
    status: "completed" as const,
    activityRunStatus: null,
  };
  const shell = presentThreadShell(EnvironmentId.make("local"), completed);
  expect(shell.pendingDelegatedWake).toBe(true);
  expect(shell.runtime?.status).toBe("idle");
  expect(shellRuntime({ ...completed, pendingDelegatedWake: false })?.status).toBe("completed");
  expect(shellRuntime({ ...completed, status: "failed" })?.status).toBe("failed");

  for (const activeStatus of ["queued", "preparing", "starting", "running", "waiting"] as const) {
    const active = shellRuntime({
      ...completed,
      activeRunId: RunId.make("run"),
      status: activeStatus,
      activityRunStatus: null,
    });
    expect(active?.status).toBe(activeStatus);
    expect(threadRuntimeIsActive(active)).toBe(true);
  }
  const activityRunning = shellRuntime({
    ...completed,
    activeRunId: RunId.make("run-2"),
    activityRunStatus: "running",
  });
  expect(activityRunning?.status).toBe("running");
  expect(threadRuntimeIsActive(activityRunning)).toBe(true);
  expect(threadRuntimeCanArchive(activityRunning)).toBe(false);

  expect(
    shellRuntime({
      ...completed,
      pendingDelegatedWake: false,
      status: "waiting",
      pendingBackgroundTasks: [{ taskId: "subagent-1", kind: "subagent" }],
    })?.status,
  ).toBe("idle");
});

it("keeps an approval available while its parent reviews it", () => {
  const shell = presentThreadShell(EnvironmentId.make("local"), {
    ...v2ThreadShell,
    pendingRuntimeRequest: {
      id: RuntimeRequestId.make("approval"),
      kind: "command",
      parentReviewStatus: "reviewing",
      createdAt: v2Now,
    },
  });
  expect(shell.hasPendingApprovals).toBe(true);
  expect(shell.pendingApprovalParentReviewStatus).toBe("reviewing");
});
