import { assert, describe } from "@effect/vitest";

import { createOxlintRuleHarness } from "../test/utils.ts";

const rule = createOxlintRuleHarness("coop/no-bare-effect-import");

describe("coop/no-bare-effect-import", () => {
  rule.valid(
    "allows subpath namespace imports from effect/*",
    `
      import * as Cause from "effect/Cause";
      import * as Effect from "effect/Effect";
      import * as Schema from "effect/Schema";
      export const x = [Cause, Effect, Schema];
    `,
  );

  rule.invalid(
    "reports bare named imports from effect",
    `
      import { Cause, Schema } from "effect";
      export const x = [Cause, Schema];
    `,
    (output) => {
      assert.match(output, /import \* as Cause from "effect\/Cause"/);
    },
  );
});
