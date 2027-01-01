import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import { vitePlusCommand } from "../../../scripts/check-changed-command.ts";

// Chromium retains iframe resources until the context closes. Bound each
// Windows process to the same 12 browser files as check:changed as the suite grows.
// oxlint-disable-next-line coop/no-global-process-runtime -- standalone launcher runs before the app runtime.
const windows = process.platform === "win32";
const shards = windows
  ? Math.max(1, Math.ceil(NodeFS.globSync("src/**/*.browser.test.{ts,tsx}").length / 12))
  : 1;
for (let shard = 1; shard <= shards; shard++) {
  const [command, args] = vitePlusCommand([
    "test",
    "run",
    "--project",
    "browser",
    `--shard=${shard}/${shards}`,
  ]);
  const result = NodeChildProcess.spawnSync(command, args, { stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}
