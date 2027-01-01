import { defineRule, type ESTree } from "@oxlint/plugins";
import * as Option from "effect/Option";

import { unwrapExpression } from "../utils.ts";

const TEST_FILE = /\.(?:test|spec)\.[cm]?[jt]sx?$|[\\/](?:tests?|__tests__)[\\/]/;
const equality = new Set(["toEqual", "toBe", "toStrictEqual"]);

function assertion(call: ESTree.CallExpression) {
  const target = call.callee;
  if (
    target.type !== "MemberExpression" ||
    target.computed ||
    target.property.type !== "Identifier"
  )
    return;
  const expect = target.object;
  if (
    expect.type !== "CallExpression" ||
    expect.callee.type !== "Identifier" ||
    expect.callee.name !== "expect"
  )
    return;
  const subject = Option.getOrUndefined(unwrapExpression(expect.arguments[0]));
  return subject && { subject, matcher: target.property.name, expected: call.arguments[0] };
}

export default defineRule({
  meta: {
    type: "problem",
    docs: {
      description: "Reject assertions that can pass without observing the expected behavior.",
    },
  },
  create(context) {
    if (!TEST_FILE.test(context.filename)) return {};
    const text = (node: ESTree.Node) => context.sourceCode.getText(node);
    function hasSizeCheck(call: ESTree.CallExpression, name: string) {
      const statement = call.parent;
      if (statement.type !== "ExpressionStatement") return false;
      const block = statement.parent;
      if (block.type !== "BlockStatement" && block.type !== "Program") return false;
      for (let i = block.body.indexOf(statement) - 1; i >= 0; i--) {
        const item = block.body[i];
        if (!item) break;
        if (item.type !== "ExpressionStatement" || item.expression.type !== "CallExpression") break;
        const prior = assertion(item.expression);
        if (!prior) break;
        const { subject, matcher, expected } = prior;
        const sized = text(subject) === name;
        if (
          matcher === "toEqual" &&
          expected?.type === "ArrayExpression" &&
          expected.elements.some((entry) => entry && entry.type !== "SpreadElement")
        ) {
          if (sized) return true;
          if (
            subject.type === "CallExpression" &&
            subject.callee.type === "MemberExpression" &&
            subject.callee.property.type === "Identifier" &&
            subject.callee.property.name === "map" &&
            text(subject.callee.object) === name
          )
            return true;
        }
        if (
          matcher === "toBe" &&
          text(subject) === name + ".length" &&
          expected?.type === "MemberExpression" &&
          expected.property.type === "Identifier" &&
          expected.property.name === "length" &&
          text(expected.object) !== name
        )
          return true;
        if (expected?.type !== "Literal" || typeof expected.value !== "number") continue;
        if (matcher === "toHaveLength" && expected.value > 0 && text(subject) === name) return true;
        if (
          text(subject) === name + ".length" &&
          ((matcher === "toBeGreaterThan" && expected.value >= 0) ||
            (matcher === "toBe" && expected.value > 0))
        )
          return true;
      }
      return false;
    }
    return {
      CallExpression(node) {
        const check = assertion(node);
        if (!check) return;
        const { subject, matcher, expected } = check;
        const size =
          subject.type === "MemberExpression" &&
          subject.property.type === "Identifier" &&
          (subject.property.name === "length" || subject.property.name === "size");
        if (
          size &&
          matcher === "toBeGreaterThanOrEqual" &&
          expected?.type === "Literal" &&
          expected.value === 0
        ) {
          context.report({
            node,
            message:
              "Assert a positive size or the exact expected count. A collection size is always nonnegative.",
          });
          return;
        }
        const boolean = expected?.type === "Literal" && expected.value === true;
        if (
          equality.has(matcher) &&
          expected &&
          ((size && subject.object.type === "Identifier" && text(subject) === text(expected)) ||
            (subject.type === "Identifier" &&
              expected.type === "Identifier" &&
              subject.name === expected.name) ||
            (subject.type === "Literal" &&
              expected.type === "Literal" &&
              subject.value === expected.value))
        ) {
          context.report({
            node,
            message: "Compare an observed value with an independent expected result.",
          });
          return;
        }
        if (!(boolean && equality.has(matcher)) && matcher !== "toBeTruthy") return;
        const fallback =
          subject.type === "LogicalExpression" &&
          (subject.operator === "??" || subject.operator === "||") &&
          subject.right.type === "Literal" &&
          subject.right.value === true;
        const predicate = fallback
          ? Option.getOrUndefined(unwrapExpression(subject.left))
          : subject;
        if (
          predicate?.type !== "CallExpression" ||
          predicate.callee.type !== "MemberExpression" ||
          predicate.callee.property.type !== "Identifier" ||
          predicate.callee.property.name !== "every"
        )
          return;
        const collection = predicate.callee.object;
        if (!fallback && hasSizeCheck(node, text(collection))) return;
        context.report({
          node,
          message:
            "Assert a non-empty collection with toHaveLength or compare the expected items directly. Handle missing values explicitly.",
        });
      },
    };
  },
});
