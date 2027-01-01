import { defineRule, type ESTree } from "@oxlint/plugins";
import * as Option from "effect/Option";

import { getPropertyName, unwrapExpression } from "../utils.ts";

const GLOBAL_OBJECTS = new Set(["globalThis", "window", "self", "global"]);
const TIMER_MODULES = new Set(["node:timers", "timers", "node:timers/promises", "timers/promises"]);
const MESSAGE =
  "Do not call bare setInterval; ungated polling wakes hidden or idle surfaces and breaks zero-idle-power guarantees. Use a visibility- and desktop-hidden-gated timer, visibleSecondTick/useLiveRefresh, or an event-driven wakeup loop.";

function staticMemberName(node: ESTree.MemberExpression): Option.Option<string> {
  if (!node.computed) {
    return getPropertyName(node.property);
  }
  const property = unwrapExpression(node.property);
  if (Option.isNone(property)) return Option.none();
  if (property.value.type === "Literal" && typeof property.value.value === "string") {
    return Option.some(property.value.value);
  }
  if (property.value.type === "TemplateLiteral" && property.value.expressions.length === 0) {
    const cooked = property.value.quasis[0]?.value.cooked;
    return typeof cooked === "string" ? Option.some(cooked) : Option.none();
  }
  return Option.none();
}

export default defineRule({
  meta: {
    type: "problem",
    docs: {
      description:
        "Disallow bare setInterval calls so polling is gated on page and desktop visibility.",
    },
    schema: [],
  },
  create(context) {
    const timerNamespaces = new Set<string>();
    const timerImports = new Set<string>();

    const isBareSetIntervalCallee = (callee: unknown): boolean => {
      const expression = unwrapExpression(callee);
      if (Option.isNone(expression)) return false;

      if (expression.value.type === "Identifier") {
        return expression.value.name === "setInterval" || timerImports.has(expression.value.name);
      }

      if (expression.value.type !== "MemberExpression") return false;
      const property = staticMemberName(expression.value);
      if (Option.isNone(property) || property.value !== "setInterval") return false;

      const object = unwrapExpression(expression.value.object);
      if (Option.isNone(object) || object.value.type !== "Identifier") return false;
      return GLOBAL_OBJECTS.has(object.value.name) || timerNamespaces.has(object.value.name);
    };

    return {
      ImportDeclaration(node) {
        if (typeof node.source.value !== "string" || !TIMER_MODULES.has(node.source.value)) return;
        for (const specifier of node.specifiers) {
          if (
            specifier.type === "ImportNamespaceSpecifier" ||
            specifier.type === "ImportDefaultSpecifier"
          ) {
            timerNamespaces.add(specifier.local.name);
            continue;
          }
          if (specifier.type === "ImportSpecifier") {
            const imported = getPropertyName(specifier.imported);
            if (Option.isSome(imported) && imported.value === "setInterval") {
              timerImports.add(specifier.local.name);
            }
          }
        }
      },
      CallExpression(node) {
        if (!isBareSetIntervalCallee(node.callee)) return;
        context.report({ node: node.callee, message: MESSAGE });
      },
    };
  },
});
