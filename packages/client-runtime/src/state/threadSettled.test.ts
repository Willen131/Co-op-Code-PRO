import { RuntimeRequestId } from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "vite-plus/test";

import {
  canSnooze,
  effectiveSnoozed,
  threadRaisedHandWhileSnoozed,
  type ThreadSnoozeShell,
} from "./threadSettled.ts";

const NOW = "2026-06-20T01:00:00.000Z";
const SNOOZED_AT = "2026-06-20T00:00:00.000Z";
const SNOOZED_UNTIL = "2026-06-20T04:00:00.000Z";
const REQUEST_AT = DateTime.makeUnsafe("2026-06-20T00:30:00.000Z");

const baseSnoozedShell: ThreadSnoozeShell = {
  hasPendingApprovals: false,
  hasPendingUserInput: false,
  snoozedAt: SNOOZED_AT,
  snoozedUntil: SNOOZED_UNTIL,
  pendingSubagentRequest: null,
  pendingGuestMessageCount: 0,
  runtime: { status: "completed", updatedAt: SNOOZED_AT },
  latestRun: { status: "completed", completedAt: SNOOZED_AT },
  source: { pendingRuntimeRequest: null },
};

describe("threadSettled snooze attention filtering", () => {
  it.each(["auth_refresh", "dynamic_tool_call"] as const)(
    "ignores %s pendingRuntimeRequest for snooze wake and canSnooze",
    (kind) => {
      const shell: ThreadSnoozeShell = {
        ...baseSnoozedShell,
        source: {
          pendingRuntimeRequest: {
            id: RuntimeRequestId.make(`req-${kind}`),
            kind,
            createdAt: REQUEST_AT,
          },
        },
      };
      expect(threadRaisedHandWhileSnoozed(shell)).toBe(false);
      expect(canSnooze(shell, { now: NOW })).toBe(true);
      expect(effectiveSnoozed(shell, { now: NOW })).toBe(true);
    },
  );

  it("wakes and blocks snooze on real approval requests, then restores snooze once cleared", () => {
    const blocked: ThreadSnoozeShell = {
      ...baseSnoozedShell,
      source: {
        pendingRuntimeRequest: {
          id: RuntimeRequestId.make("req-cmd"),
          kind: "command",
          createdAt: REQUEST_AT,
        },
      },
    };
    expect(threadRaisedHandWhileSnoozed(blocked)).toBe(true);
    expect(canSnooze(blocked, { now: NOW })).toBe(false);
    expect(effectiveSnoozed(blocked, { now: NOW })).toBe(false);

    // Reverse clearing: resolving the approval restores snoozed state and snooze eligibility.
    const cleared: ThreadSnoozeShell = {
      ...blocked,
      source: { pendingRuntimeRequest: null },
    };
    expect(threadRaisedHandWhileSnoozed(cleared)).toBe(false);
    expect(canSnooze(cleared, { now: NOW })).toBe(true);
    expect(effectiveSnoozed(cleared, { now: NOW })).toBe(true);
  });
});
