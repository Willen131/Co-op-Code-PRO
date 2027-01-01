// @effect-diagnostics nodeBuiltinImport:off - standalone workspace cleanup script with no Effect runtime.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const ROOT = NodePath.resolve(import.meta.dirname, "..");

const CLEAN_PATTERNS = [
  "node_modules",
  "apps/*/node_modules",
  "packages/*/node_modules",
  "apps/*/dist",
  "packages/*/dist",
  ".vite-plus",
  "apps/*/.vite-plus",
  "packages/*/.vite-plus",
] as const;

for (const relative of NodeFS.globSync([...CLEAN_PATTERNS], { cwd: ROOT })) {
  NodeFS.rmSync(NodePath.join(ROOT, relative), { recursive: true, force: true });
}
