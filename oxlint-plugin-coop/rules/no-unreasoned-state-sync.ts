import { defineRule, type ESTree } from "@oxlint/plugins";

const HOOKS = new Set(["useEffect", "useLayoutEffect", "useInsertionEffect"]);
const TEST_FILE = /\.(?:test|spec)\.[cm]?[jt]sx?$|[\\/](?:tests?|__tests__)[\\/]/;

function callName(node: ESTree.CallExpression) {
  const callee = node.callee;
  if (callee.type === "Identifier") return callee.name;
  return callee.type === "MemberExpression" &&
    !callee.computed &&
    callee.property.type === "Identifier"
    ? callee.property.name
    : undefined;
}

function resource(node: ESTree.Expression) {
  if (node.type !== "CallExpression") return;
  const name = callName(node);
  if (name === "setInterval") return "clearInterval";
  if (name === "addEventListener") return "removeEventListener";
  if (name === "subscribe") return "unsubscribe";
  return;
}

export default defineRule({
  meta: {
    type: "problem",
    docs: { description: "Detect state mirrors and effect resources without cleanup." },
  },
  create(context) {
    if (
      TEST_FILE.test(context.filename) ||
      !/use(?:Layout|Insertion)?Effect/.test(context.sourceCode.text)
    )
      return {};
    function isStateSetter(id: ESTree.IdentifierReference) {
      let scope = context.sourceCode.getScope(id);
      while (true) {
        const variable = scope.set.get(id.name);
        if (variable)
          return variable.defs.some(({ node }) => {
            if (node.type !== "VariableDeclarator" || node.id.type !== "ArrayPattern") return false;
            const setter = node.id.elements[1];
            return (
              setter?.type === "Identifier" &&
              setter.name === id.name &&
              node.init?.type === "CallExpression" &&
              callName(node.init) === "useState"
            );
          });
        if (!scope.upper) return false;
        scope = scope.upper;
      }
    }
    return {
      CallExpression(node) {
        if (!HOOKS.has(callName(node) ?? "")) return;
        const [callback, deps] = node.arguments;
        if (callback?.type !== "ArrowFunctionExpression" && callback?.type !== "FunctionExpression")
          return;
        const body = callback.body;
        if (!body) return;
        const statements = body.type === "BlockStatement" ? body.body : [];
        const only = statements.length === 1 ? statements[0] : undefined;
        const direct =
          body.type !== "BlockStatement"
            ? body
            : only?.type === "ExpressionStatement"
              ? only.expression
              : undefined;
        if (
          direct?.type === "CallExpression" &&
          direct.callee.type === "Identifier" &&
          direct.arguments.length === 1 &&
          deps?.type === "ArrayExpression"
        ) {
          const input = direct.arguments[0];
          if (
            input?.type === "Identifier" &&
            deps.elements.some((dep) => dep?.type === "Identifier" && dep.name === input.name) &&
            isStateSetter(direct.callee)
          ) {
            context.report({
              node: direct,
              message:
                "Compute this value during render instead of copying a dependency into state. For a reset, key the component by its owner.",
            });
          }
        }

        if (
          statements.some((statement) => {
            if (statement.type !== "ReturnStatement" || !statement.argument) return false;
            const cleanup = statement.argument;
            if (cleanup.type === "Literal") return false;
            if (cleanup.type !== "ArrowFunctionExpression" && cleanup.type !== "FunctionExpression")
              return cleanup.type !== "Identifier" || cleanup.name !== "undefined";
            return (
              cleanup.body &&
              (cleanup.body.type !== "BlockStatement" || cleanup.body.body.length > 0)
            );
          })
        )
          return;
        const allocations = statements.flatMap((statement) => {
          if (statement.type === "ExpressionStatement") return [statement.expression];
          if (statement.type === "VariableDeclaration")
            return statement.declarations.flatMap((d) => (d.init ? [d.init] : []));
          return [];
        });
        if (body.type !== "BlockStatement" && resource(body) !== "unsubscribe")
          allocations.push(body);
        for (const allocation of allocations) {
          const release = resource(allocation);
          if (release)
            context.report({
              node: allocation,
              message:
                "Return an effect cleanup that calls " +
                release +
                " on dependency changes and unmount.",
            });
        }
      },
    };
  },
});
