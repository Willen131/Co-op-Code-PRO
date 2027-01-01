import * as NodeChildProcess from "node:child_process";
import { vitePlusCommand } from "../../../scripts/check-changed-command.ts";
import { buildWireBinaries } from "./rustWireBinaries.ts";

const { matrix, runtime } = buildWireBinaries();
const [command, args] = vitePlusCommand([
  "test",
  "run",
  "--config",
  "../../vite.config.ts",
  "--dir",
  ".",
  ...process.argv.slice(2),
]);
const result = NodeChildProcess.spawnSync(command, args, {
  stdio: "inherit",
  env: { ...process.env, COOP_WIRE_MATRIX: matrix, COOP_WIRE_RUNTIME: runtime },
});
if (result.error) throw result.error;
process.exitCode = result.status ?? 1;
