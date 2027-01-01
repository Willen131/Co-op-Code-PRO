import { describe } from "@effect/vitest";

import { createOxlintRuleHarness } from "../test/utils.ts";

const rule = createOxlintRuleHarness("coop/no-bare-set-interval");

describe("coop/no-bare-set-interval", () => {
  rule.valid(
    "allows setInterval types, clearInterval, and feature detection",
    `
      let handle: ReturnType<typeof setInterval> | undefined;
      export const supported = typeof setInterval === "function";
      export function stop() {
        clearInterval(handle);
      }
    `,
  );

  rule.valid(
    "allows setTimeout and custom object setInterval methods",
    `
      const scheduler = { setInterval: (_fn: () => void, _ms: number) => 1 };
      export const a = setTimeout(() => {}, 100);
      export const b = scheduler.setInterval(() => {}, 100);
    `,
  );

  rule.invalid(
    "reports a direct setInterval call",
    `export const timer = setInterval(() => {}, 1000);`,
  );

  rule.invalid(
    "reports window.setInterval and globalThis.setInterval calls",
    `
      export const a = window.setInterval(() => {}, 1000);
      export const b = globalThis.setInterval(() => {}, 1000);
    `,
  );

  rule.invalid(
    "reports computed and optional-chained global setInterval calls",
    `
      export const a = globalThis["setInterval"](() => {}, 1000);
      export const b = window?.[\`setInterval\`](() => {}, 1000);
      export const c = self.setInterval(() => {}, 1000);
    `,
  );

  rule.invalid(
    "reports setInterval imported from node:timers or timers/promises",
    `
      import { setInterval as poll } from "node:timers";
      import * as Timers from "node:timers/promises";
      export const a = poll(() => {}, 1000);
      export const b = Timers.setInterval(1000);
    `,
  );
});
