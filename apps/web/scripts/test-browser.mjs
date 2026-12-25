import * as NodeChildProcess from "node:child_process";

// Chromium retains shared memory across iframes, exhausting Windows commit on long runs.
// oxlint-disable-next-line coop/no-global-process-runtime -- standalone launcher runs before the app runtime.
const shards = process.platform === "win32" ? 12 : 1;
for (let shard = 1; shard <= shards; shard++) {
  const result = NodeChildProcess.spawnSync(
    "vp",
    ["test", "run", "--project", "browser", `--shard=${shard}/${shards}`],
    {
      stdio: "inherit",
    },
  );
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}
