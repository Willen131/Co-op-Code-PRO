import * as Schema from "effect/Schema";
import { expect, it } from "vite-plus/test";
import { DesktopThreadNotification, DesktopThreadNotificationTarget } from "./ipc.ts";

const decode = Schema.decodeSync(DesktopThreadNotification);
const valid = Schema.is(DesktopThreadNotificationTarget);
const isNotification = Schema.is(DesktopThreadNotification);

it("restricts notification destinations while leaving display text intact", () => {
  const target = { environmentId: "ssh:dev", threadId: "th_1-2.3" };
  const input = {
    ...target,
    deliveryId: "msg-1",
    title: "<&>",
    body: "A & B",
    source: "Dev",
    openLabel: "Open",
  };
  expect(decode(input)).toEqual(input);
  for (const id of ["", "..", "a/b", "a?b", "a#b", "a\n", "%2f", "x".repeat(257)]) {
    expect(valid({ ...target, threadId: id })).toBe(false);
    expect(valid({ ...target, environmentId: id })).toBe(false);
    expect(isNotification({ ...input, deliveryId: id })).toBe(false);
  }
});
