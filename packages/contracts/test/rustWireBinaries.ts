import * as NodeChildProcess from "node:child_process";
import * as NodeURL from "node:url";
import * as Schema from "effect/Schema";

const isTestArtifact = Schema.is(
  Schema.Struct({
    reason: Schema.Literal("compiler-artifact"),
    profile: Schema.Struct({ test: Schema.Literal(true) }),
    target: Schema.Struct({ name: Schema.String }),
    executable: Schema.String,
  }),
);

const matrixTarget = "provider_11_drivers_matrix";
const REPO_ROOT = NodeURL.fileURLToPath(new URL("../../..", import.meta.url));

// Use Cargo's actual artifact paths even with a custom target directory or build layout.
export function buildWireBinaries() {
  const testBinaries = new Map<string, string>();
  const output = NodeChildProcess.execFileSync(
    "cargo",
    [
      "test",
      "--locked",
      "--no-run",
      "--message-format=json-render-diagnostics",
      "-p",
      "coop-server-runtime",
      "--lib",
      "--test",
      matrixTarget,
    ],
    { cwd: REPO_ROOT, encoding: "utf8", maxBuffer: 16 * 1024 * 1024 },
  );
  for (const line of output.trim().split("\n")) {
    const artifact: unknown = JSON.parse(line);
    if (isTestArtifact(artifact)) testBinaries.set(artifact.target.name, artifact.executable);
  }
  const matrix = testBinaries.get(matrixTarget);
  const runtime = testBinaries.get("coop_server_runtime");
  if (!matrix || !runtime) throw new Error("Cargo did not produce both wire test binaries");
  return { matrix, runtime };
}
