import { defineRule } from "@oxlint/plugins";

const literalStringValue = (node: unknown): string | undefined => {
  if (typeof node !== "object" || node === null) return undefined;
  if (!("type" in node) || node.type !== "Literal") return undefined;
  if (!("value" in node) || typeof node.value !== "string") return undefined;
  return node.value;
};

export default defineRule({
  meta: {
    type: "problem",
    docs: {
      description: "Forbid bare imports from 'effect'; require subpath namespace imports.",
    },
  },
  create(context) {
    return {
      ImportDeclaration(node) {
        const source = literalStringValue(node.source);
        if (source !== "effect") return;

        const firstName =
          node.specifiers[0]?.type === "ImportSpecifier" &&
          "imported" in node.specifiers[0] &&
          node.specifiers[0].imported &&
          typeof node.specifiers[0].imported === "object" &&
          "name" in node.specifiers[0].imported &&
          typeof node.specifiers[0].imported.name === "string"
            ? node.specifiers[0].imported.name
            : "Effect";

        context.report({
          node,
          message: `Import from the subpath namespace instead of bare "effect", e.g. \`import * as ${firstName} from "effect/${firstName}"\`.`,
        });
      },
    };
  },
});
