import { assert, describe } from "@effect/vitest";

import { createOxlintRuleHarness } from "../test/utils.ts";

const lint = createOxlintRuleHarness("coop/no-vacuous-assertion", {
  filename: "apps/web/src/sample.test.ts",
});

describe("coop/no-vacuous-assertion", () => {
  lint.invalid(
    "rejects constants and self comparisons",
    `expect(true).toBe(true);
     expect(actual).toEqual(actual);`,
    (output) => assert.strictEqual(output.match(/independent/g)?.length, 2),
  );
  lint.invalid(
    "rejects missing or empty subjects, including inside waitFor",
    `expect(rows?.every(ok) ?? true).toBe(true);
     await vi.waitFor(() => expect(screen.buttons("Save").every(ok)).toBe(true));
     expect(other).toHaveLength(2);
     expect(rows.every(ok)).toBe(true);`,
    (output) => assert.strictEqual(output.match(/non-empty/g)?.length, 3),
  );
  lint.invalid(
    "does not use a stale size check after mutation, or accept a size comparison with itself",
    `expect(rows).toHaveLength(2);
     rows.pop();
     rows.pop();
     expect(rows.every(ok)).toBe(true);
     expect(rows.length).toBe(rows.length);
     expect(rows.length).toBeGreaterThanOrEqual(0);`,
    (output) => assert.strictEqual(output.match(/coop\(no-vacuous-assertion\)/g)?.length, 3),
  );
  lint.valid(
    "accepts a proven collection and repeated calls testing reference identity",
    `expect(rows).toHaveLength(2);
     expect(rows.every(ok)).toBe(true);
     expect(atom(id)).toBe(atom(id));
     expect(rows.every(ok)).toBe(false);`,
  );
});
