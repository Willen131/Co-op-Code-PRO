import { describe, expect, it } from "vite-plus/test";

import {
  resolveThreadDetailsVisibility,
  setThreadDetailsItem,
  THREAD_DETAILS_ITEMS,
} from "./threadDetailsItems";

const servers = THREAD_DETAILS_ITEMS.find((item) => item.id === "servers")!;

describe("thread details items", () => {
  it("ignores retired quota settings and keeps context visible by default", () => {
    const visible = resolveThreadDetailsVisibility({
      threadDetailsItems: { usage: true },
      threadDetailsUsageEnabled: true,
    });
    expect(visible).not.toHaveProperty("usage");
    expect(visible.context).toBe(true);
  });
  it("stores only choices that differ from the default", () => {
    const hidden = { threadDetailsItems: { servers: false }, threadDetailsUsageEnabled: false };
    expect(setThreadDetailsItem(hidden, servers, true)).toEqual({});
  });
});
