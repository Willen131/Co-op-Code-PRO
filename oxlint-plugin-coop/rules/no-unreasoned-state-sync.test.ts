import { assert, describe } from "@effect/vitest";

import { createOxlintRuleHarness } from "../test/utils.ts";

const reports = (output: string) => output.match(/coop\(no-unreasoned-state-sync\)/g)?.length ?? 0;
const lint = (filename: string) =>
  createOxlintRuleHarness("coop/no-unreasoned-state-sync", { filename });

const component = lint("apps/web/src/Panel.tsx");

describe("coop/no-unreasoned-state-sync", () => {
  component.invalid(
    "reports a state mirror even when the setter has a custom name",
    `function Panel({ value }) {
      const [copy, update] = React.useState(value);
      React.useLayoutEffect(() => update(value), [value]);
      return copy;
    }`,
    (output) => assert.match(output, /during render/),
  );

  component.invalid(
    "rejects an interval and a listener left behind on unmount",
    `useEffect(() => { window.setInterval(refresh, 100); }, []);
     useEffect(() => { window.addEventListener("resize", resize); }, []);`,
    (output) => {
      assert.strictEqual(reports(output), 2);
      assert.match(output, /cleanup/);
    },
  );

  component.invalid(
    "does not treat an empty cleanup as releasing the interval",
    `useEffect(() => {
       const timer = setInterval(refresh, 100);
       return () => {};
     }, []);`,
    (output) => assert.match(output, /clearInterval/),
  );
  component.valid(
    "allows external work and disposed subscriptions without a suppression",
    `useEffect(() => { document.title = title; }, [title]);
     useEffect(() => subscribe(listener), [listener]);
     useEffect(() => {
       const timer = setInterval(refresh, 100);
       return () => clearInterval(timer);
     }, [refresh]);`,
  );

  component.valid(
    "ignores comments, strings and lookalike names",
    `// useEffect(() => {}) in a comment
/* React.useLayoutEffect(() => {}) */
const label = "useEffect(() => {})";
const pipeline = Effect.matchCauseEffect(effect, {});
const alias = useEffect;
`,
  );

  for (const filename of [
    "apps/web/src/Panel.test.tsx",
    "apps/web/src/Panel.spec.tsx",
    "apps/web/tests/Panel.tsx",
  ]) {
    lint(filename).valid(
      `skips ${filename}`,
      `export function Panel() { useEffect(() => { setInterval(refresh, 100); }, []); return null; }`,
    );
  }
});
