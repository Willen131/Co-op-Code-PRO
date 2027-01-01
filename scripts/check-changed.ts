// @effect-diagnostics nodeBuiltinImport:off - hashes inputs with node:crypto and sizes the budget with node:os.
// Checks uncommitted, untracked and committed changes against the closest remote main or a ref.
//   vp run check:changed                  compare against the closest merge base with any remote main
//   vp run check:changed <ref>            compare against the merge base with <ref>
//   vp run check:changed --concurrency 1  run the steps one at a time
import * as NodeCrypto from "node:crypto";
import * as NodeOS from "node:os";

import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as HostProcess from "@coop-code/shared/HostProcess";
import * as Arr from "effect/Array";
import * as Clock from "effect/Clock";
import * as Config from "effect/Config";
import * as Console from "effect/Console";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import type * as PlatformError from "effect/PlatformError";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import { Argument, Command, Flag } from "effect/cli";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

import { decide, readWorkspace } from "../.github/scripts/ci-changes.cjs";
import { vitePlusCommand } from "./check-changed-command.ts";

const GiB = 1024 ** 3;

// A typecheck or test step can take several cores and gigabytes of memory, so
// allow one step per two cores and per 6 GiB of available memory.
export const defaultConcurrency = (cores: number, availableBytes: number) =>
  Math.max(1, Math.min(Math.floor(cores / 2), Math.floor(availableBytes / (6 * GiB))));

export type Outcome = "pass" | "FAIL" | "TIMEOUT";

export interface Step<R> {
  readonly name: string;
  readonly run: Effect.Effect<{ readonly ok: boolean; readonly output: string }, never, R>;
  // Budget slots the step holds: one per worker it runs in parallel.
  readonly weight?: number;
  // Vitest runs started together race to rebuild node_modules/.vitest-cache (ENOTEMPTY).
  readonly serial?: boolean;
}

const DEFAULT_MAX_STEP_OUTPUT_LINES = 80;
const DEFAULT_MAX_STEP_OUTPUT_CHARS = 8_000;

export function formatStepOutput(
  output: string,
  options: {
    readonly maxLines?: number;
    readonly maxChars?: number;
    readonly fullOutput?: boolean;
  } = {},
): string {
  const trimmed = output.trimEnd();
  if (!trimmed || options.fullOutput) return trimmed;
  const maxLines = options.maxLines ?? DEFAULT_MAX_STEP_OUTPUT_LINES;
  const maxChars = options.maxChars ?? DEFAULT_MAX_STEP_OUTPUT_CHARS;
  const lines = trimmed.split(/\r?\n/);
  let bounded = trimmed;
  if (lines.length > maxLines) {
    const headCount = Math.max(1, Math.floor((maxLines * 2) / 3));
    const tailCount = Math.max(1, maxLines - headCount);
    const omitted = lines.length - headCount - tailCount;
    bounded = [
      ...lines.slice(0, headCount),
      `... (${omitted} lines omitted; set CHECK_CHANGED_FULL_OUTPUT=1 for full output)`,
      ...lines.slice(-tailCount),
    ].join("\n");
  }
  if (bounded.length > maxChars) {
    const headChars = Math.max(1, Math.floor((maxChars * 2) / 3));
    const tailChars = Math.max(1, maxChars - headChars);
    const omittedChars = bounded.length - headChars - tailChars;
    return (
      `${bounded.slice(0, headChars)}\n` +
      `... (${omittedChars} chars omitted; set CHECK_CHANGED_FULL_OUTPUT=1 for full output)\n` +
      bounded.slice(-tailChars)
    );
  }
  return bounded;
}

// Interrupting a step at its timeout closes the scopes of the processes it
// spawned, which kills each one's process group.
export const runSteps = Effect.fn("checkChanged.runSteps")(function* <R>(
  steps: ReadonlyArray<Step<R>>,
  options: {
    readonly concurrency: number;
    readonly timeoutSeconds: number;
    readonly fullOutput?: boolean;
  },
) {
  const budget = yield* Semaphore.make(options.concurrency);
  // Steps claim budget one at a time, in order: Semaphore lets a light request
  // take free slots ahead of a waiting heavier one, which would delay typecheck.
  const admission = yield* Semaphore.make(1);
  const serial = yield* Semaphore.make(1);
  return yield* Effect.forEach(
    steps,
    (step) => {
      const timed = Effect.gen(function* () {
        const started = yield* Clock.currentTimeMillis;
        const result = yield* Effect.timeoutOption(step.run, `${options.timeoutSeconds} seconds`);
        const seconds = ((yield* Clock.currentTimeMillis) - started) / 1000;
        const outcome: Outcome = Option.match(result, {
          onNone: () => "TIMEOUT",
          onSome: ({ ok }) => (ok ? "pass" : "FAIL"),
        });
        const time =
          outcome === "TIMEOUT"
            ? `killed after ${options.timeoutSeconds}s`
            : `${seconds.toFixed(1)}s`;
        yield* Console.log(`\n> vp ${step.name}  ${outcome}  ${time}`);
        const rawOutput = Option.getOrUndefined(result)?.output ?? "";
        const output = formatStepOutput(rawOutput, { fullOutput: options.fullOutput ?? false });
        if (output) yield* Console.log(output);
        return { name: step.name, outcome, time };
      });
      const slots = Math.min(step.weight ?? 1, options.concurrency);
      const limited = Effect.acquireUseRelease(
        admission.withPermit(budget.take(slots)),
        () => timed,
        () => budget.release(slots),
      );
      return step.serial ? serial.withPermit(limited) : limited;
    },
    { concurrency: "unbounded" },
  );
});

const CacheEntry = Schema.fromJsonString(
  Schema.Struct({ key: Schema.String, summary: Schema.Array(Schema.String) }),
);
const decodeCacheEntry = Schema.decodeEffect(CacheEntry);
const encodeCacheEntry = Schema.encodeEffect(CacheEntry);
const decodeRootPackageJson = Schema.decodeEffect(
  Schema.fromJsonString(
    Schema.Struct({
      scripts: Schema.Struct({
        "knip:check:files": Schema.String,
        "knip:check:exports": Schema.String,
      }),
    }),
  ),
);

const collectBytes = (stream: Stream.Stream<Uint8Array, PlatformError.PlatformError>) =>
  Stream.runCollect(stream).pipe(Effect.map((chunks) => Buffer.concat(chunks)));

// Fails on a nonzero exit: an empty file list from a broken index would
// otherwise pass as "no changes". quotePath=false keeps non-ASCII paths as real
// paths instead of quoted escapes.
export const git = Effect.fn("checkChanged.git")(function* (
  cwd: string,
  args: ReadonlyArray<string>,
) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  return yield* Effect.scoped(
    Effect.gen(function* () {
      const handle = yield* spawner.spawn(
        ChildProcess.make("git", ["-c", "core.quotePath=false", ...args], { cwd }),
      );
      const [stdout, stderr, exitCode] = yield* Effect.all(
        [collectBytes(handle.stdout), collectBytes(handle.stderr), handle.exitCode],
        { concurrency: "unbounded" },
      );
      if (exitCode !== 0) {
        return yield* Effect.fail(
          `check:changed: git ${args.join(" ")} exited with ${exitCode}: ${stderr.toString().trim()}`,
        );
      }
      return stdout;
    }),
  );
});
export const gitLines = (cwd: string, args: ReadonlyArray<string>) =>
  git(cwd, args).pipe(Effect.map((stdout) => stdout.toString().split("\n").filter(Boolean)));

// Ignored files that checks read: generated sources, declarations, and env files.
const checkInput = /(^|\/)\.(generated|astro)\/|\.d\.ts$|(^|\/)\.env[^/]*$/;
const inNodeModules = /(^|\/)node_modules\//;

// Pathspecs don't stop git from walking an ignored directory, and on Windows it follows pnpm's
// junctions in node_modules until MAX_PATH. `--directory` lists one without entering it.
export const ignoredCheckInputs = Effect.fn("checkChanged.ignoredCheckInputs")(function* (
  root: string,
) {
  const list = (args: ReadonlyArray<string>) =>
    git(root, ["ls-files", "-z", ...args]).pipe(
      Effect.map((stdout) => stdout.toString().split("\0").filter(Boolean)),
    );
  const ignored = ["--others", "--ignored", "--exclude-standard"];
  // `--directory` hides a directory where the index has a file; `-k` lists those.
  const [listed, replaced] = yield* Effect.all(
    [list([...ignored, "--directory"]), list(["-k", "--directory"])],
    { concurrency: 2 },
  );
  const entries = [...new Set([...listed, ...replaced])].sort();
  // git lists an untracked directory whose contents are all ignored together with them;
  // listing it again would walk its node_modules.
  const directories = entries.filter(
    (entry, index) =>
      entry.endsWith("/") &&
      !entry.startsWith(".coop-code/") &&
      !inNodeModules.test(entry) &&
      !entries[index + 1]?.startsWith(entry),
  );
  const files = entries.filter((entry) => !entry.endsWith("/"));
  // Calls fit Windows' 32,767-character command line: 16 covers `:(literal)`, quotes, a space.
  // `.git/` matches nothing; it stops git starting its walk inside a nested repository.
  const longest = directories.reduce((max, dir) => Math.max(max, dir.length), 0);
  const size = Math.max(1, Math.floor(30_000 / (longest + 16)));
  for (let start = 0; start < directories.length; start += size) {
    const batch = directories.slice(start, start + size).map((dir) => `:(literal)${dir}`);
    for (const file of yield* list([...ignored, "--", ":(literal).git/", ...batch]))
      files.push(file);
  }
  // A nested repository is listed by its directory, as the old pathspecs listed it.
  return files
    .filter((file) => !inNodeModules.test(file) && (file.endsWith("/") || checkInput.test(file)))
    .sort();
});

export const comparisonBase = Effect.fn("checkChanged.comparisonBase")(function* (
  root: string,
  explicitRef: Option.Option<string>,
) {
  const candidates = Option.isSome(explicitRef)
    ? [{ ref: explicitRef.value, rev: explicitRef.value }]
    : (yield* gitLines(root, ["remote"])).map((name) => ({
        ref: name + "/main",
        rev: "refs/remotes/" + name + "/main",
      }));
  let closest: { ref: string; base: string; ahead: number } | undefined;
  for (const { ref, rev } of candidates) {
    const base = yield* git(root, ["merge-base", "HEAD", rev]).pipe(
      Effect.map((stdout) => stdout.toString().trim()),
      Effect.orElseSucceed(() => undefined),
    );
    if (!base) continue;
    const ahead = Number((yield* git(root, ["rev-list", "--count", base + "..HEAD"])).toString());
    if (!closest || ahead < closest.ahead) closest = { ref, base, ahead };
  }
  if (!closest) {
    const tried = candidates.map(({ ref }) => ref).join(", ") || "a remote main";
    return yield* Effect.fail(
      "check:changed: no merge base with " + tried + ". Run git fetch or pass a ref.",
    );
  }
  return closest;
});

// CI's lint and knip also read Astro components' frontmatter.
const CODE = /\.(?:[cm]?[jt]sx?|astro)$/;
const TEST = /\.test\.[cm]?[jt]sx?$/;
// CI runs the .github/scripts tests with `node --test`; vitest passes a failing node:test file.
const NODE_TEST = /^\.github[/\\]scripts[/\\]/;
export const splitTests = (tests: Iterable<string>) => {
  const all = [...tests];
  return {
    vitestTests: all.filter((file) => !NODE_TEST.test(file)),
    nodeTests: all.filter((file) => NODE_TEST.test(file)),
  };
};
// At 24 full application graphs per context, Chromium can fail to import
// a late iframe even with a single check worker. Release the context sooner.
// Keep the browser graph bounded and never retry or discard a failed batch.
export const vitestBatches = (files: ReadonlyArray<string>) => {
  const unique = new Set(files.map((file) => file.replaceAll("\\", "/")));
  const unit: string[] = [];
  const browser: string[] = [];
  for (const file of unique) {
    const group = /\.browser\.test\.[cm]?[jt]sx?$/.test(file) ? browser : unit;
    group.push(file);
  }
  return [...fileBatches(unit), ...Arr.chunksOf(browser, 12)];
};

// CreateProcessW counts UTF-16 units, including the Node and vp paths and
// quoting. Leave headroom below its 32,767-unit limit for the command itself.
export function fileBatches(files: ReadonlyArray<string>): string[][] {
  const result: string[][] = [];
  let batch: string[] = [];
  let size = 0;
  for (const file of files) {
    const cost = file.length + 3;
    if (batch.length && size + cost > 24_000) {
      result.push(batch);
      batch = [];
      size = 0;
    }
    batch.push(file);
    size += cost;
  }
  if (batch.length) result.push(batch);
  return result;
}
const escapeRegExp = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

// A flag wins over its environment variable; either must be a positive integer.
const override = Effect.fn("checkChanged.override")(function* (
  flagName: string,
  flag: Option.Option<number>,
  envName: string,
) {
  const [name, value] = Option.isSome(flag)
    ? [`--${flagName}`, flag]
    : [envName, yield* Config.option(Config.Int(envName))];
  if (Option.isSome(value) && value.value < 1) {
    return yield* Effect.fail(`check:changed: ${name} must be a positive integer.`);
  }
  return value;
});

const checkChanged = Effect.fn("checkChanged")(function* (input: {
  readonly ref: Option.Option<string>;
  readonly concurrency: Option.Option<number>;
  readonly timeout: Option.Option<number>;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const root = yield* path.fromFileUrl(new URL("..", import.meta.url));
  const inRoot = (file: string) => path.join(root, file);

  // macOS counts its file cache as used, so available memory there would
  // starve a large Mac. Elsewhere availableMemory() honors a cgroup limit.
  const platform = yield* HostProcess.Platform;
  const concurrency = Option.getOrElse(
    yield* override("concurrency", input.concurrency, "CHECK_CHANGED_CONCURRENCY"),
    () =>
      defaultConcurrency(
        NodeOS.availableParallelism(),
        platform === "darwin" ? NodeOS.totalmem() : process.availableMemory(),
      ),
  );
  const timeoutSeconds = Option.getOrElse(
    yield* override("timeout", input.timeout, "CHECK_CHANGED_TIMEOUT"),
    () => 900,
  );

  const lines = (...args: Array<string>) => gitLines(root, args);

  const { ref, base } = yield* comparisonBase(root, input.ref);
  // --no-renames lists a rename as its old and new path, as CI does.
  const changedFiles = lines("diff", "--name-only", "--no-renames", base, "--");
  const untrackedFiles = lines("ls-files", "--others", "--exclude-standard");
  const files = [...new Set([...(yield* changedFiles), ...(yield* untrackedFiles)])].sort();

  if (files.length === 0) {
    yield* Console.log(`check:changed: no changes since ${base.slice(0, 12)} (${ref}).`);
    return true;
  }
  yield* Console.log(`check:changed: ${files.length} files since ${base.slice(0, 12)} (${ref})`);

  // Ignored generated sources, declarations, env files, and install state affect check results.
  // Include them in the key, but skip large ignored folders that no check reads.
  // Recompute after a passing run so edits made during it are never cached as passing.
  const ci = Option.getOrElse(yield* Config.option(Config.String("CI")), () => "");
  const inputKey = Effect.gen(function* () {
    const hash = NodeCrypto.createHash("sha256");
    // CI changes test behavior (vite.config.ts rejects .only under CI).
    hash.update(`${process.version}\0${base}\0${ci}\0`);
    hash.update(
      yield* git(root, [
        "diff",
        "--binary",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        base,
        "--",
      ]),
    );
    const ignored = yield* ignoredCheckInputs(root);
    for (const file of [
      // Raw bytes of changed files too: .gitattributes normalizes line endings in
      // the diff, but the formatter reads the file as it is on disk.
      ...(yield* changedFiles),
      ...(yield* untrackedFiles),
      ...ignored,
      "node_modules/.modules.yaml",
      "node_modules/.pnpm/lock.yaml",
    ]) {
      hash.update(`\0${file}\0`);
      // Untracked nested repositories are listed as directories.
      const info = yield* Effect.option(fs.stat(inRoot(file)));
      if (Option.isSome(info) && info.value.type === "File") {
        hash.update(yield* fs.readFile(inRoot(file)));
      }
    }
    return hash.digest("hex");
  });
  const key = yield* inputKey;
  const cachePath = inRoot("node_modules/.cache/check-changed.json");
  // A missing or unreadable cache is a miss, never a failure.
  const cached = yield* fs
    .readFileString(cachePath)
    .pipe(Effect.flatMap(decodeCacheEntry), Effect.option);
  if (Option.isSome(cached) && cached.value.key === key) {
    yield* Console.log("Nothing changed since the last passing run.\n");
    for (const line of cached.value.summary) yield* Console.log(line);
    return true;
  }

  const present = yield* Effect.filter(files, (file) => fs.exists(inRoot(file)));
  const code = present.filter((file) => CODE.test(file));
  const packages = readWorkspace();
  const { affected, outputs } = decide(files, packages, false);

  // Changed test files, and the test files beside a changed source file
  // (foo.ts -> foo.test.ts, foo.browser.test.tsx). Vitest's import-graph
  // `related` reaches most of a package: one leaf server file pulled in 252 of
  // 406 server test files and took 7 minutes. CI runs the rest.
  const tests = new Set(code.filter((file) => TEST.test(file)));
  for (const file of code) {
    const dir = path.dirname(file);
    const prefix = `${path.basename(file).replace(CODE, "")}.`;
    for (const entry of yield* fs.readDirectory(inRoot(dir))) {
      if (entry.startsWith(prefix) && TEST.test(entry)) tests.add(path.join(dir, entry));
    }
  }
  const { vitestTests, nodeTests } = splitTests(tests);

  const compilerTest = "apps/web/src/reactCompilerCoverage.test.ts";
  const compilerCases = present
    .filter(
      (file) =>
        file.startsWith("apps/web/src/") &&
        /\.tsx?$/.test(file) &&
        !/\.(test|browser|gen)\.tsx?$/.test(file) &&
        !tests.has(compilerTest),
    )
    .map((file) => `compiles ${escapeRegExp(file).replaceAll("/", "[/\\\\]")}$`);

  // knip:check cannot be scoped to a package. Any code change can leave a file,
  // export, or dependency unused (removing the last import of a helper does), so
  // it runs whenever code or a manifest changes.
  const runKnip = files.some(
    (file) => CODE.test(file) || path.basename(file) === "package.json" || file === "knip.jsonc",
  );
  // CI runs knip:check as a task that depends on one script per pass. The passes
  // do not depend on each other, so they run side by side here.
  const rootPackage = yield* fs
    .readFileString(inRoot("package.json"))
    .pipe(Effect.flatMap(decodeRootPackageJson), Effect.orDie);
  const knipPasses: Array<Array<string>> = [];
  for (const command of [
    rootPackage.scripts["knip:check:files"],
    rootPackage.scripts["knip:check:exports"],
  ]) {
    const [bin, ...args] = command.trim().split(/\s+/);
    if (bin !== "knip" || /["'$\\|;&<>]/.test(command)) {
      return yield* Effect.fail(`check:changed cannot split knip:check: ${command}`);
    }
    knipPasses.push(["exec", "knip", ...args]);
  }

  // A version bump can leave a patch unused, causing pnpm to reject the install
  // with ERR_PNPM_UNUSED_PATCH. Check it here as Release Smoke does in CI.
  const runPatchCheck = files.some(
    (file) =>
      file === "pnpm-workspace.yaml" ||
      file === "pnpm-lock.yaml" ||
      file === ".pnpmfile.cjs" ||
      file.startsWith("patches/") ||
      path.basename(file) === "package.json",
  );

  // Output is piped, so keep the colors a terminal would get.
  const env = process.stdout.isTTY ? { FORCE_COLOR: "1" } : {};
  const vp = (args: ReadonlyArray<string>, cwd = root) =>
    Effect.scoped(
      Effect.gen(function* () {
        const [command, commandArgs] = vitePlusCommand(args, platform);
        const handle = yield* spawner.spawn(
          ChildProcess.make(command, commandArgs, {
            cwd,
            env,
            extendEnv: true,
            forceKillAfter: "5 seconds",
          }),
        );
        const [output, exitCode] = yield* Effect.all(
          [Stream.mkString(Stream.decodeText(handle.all)), handle.exitCode],
          { concurrency: 2 },
        );
        return { ok: exitCode === 0, output };
      }),
    ).pipe(Effect.catch((error) => Effect.succeed({ ok: false, output: error.message })));

  // Resolve without the lockfile in a temp copy to preserve the working tree and lockfile.
  // Cached registry metadata limits this to patches stranded by local changes, not registry drift.
  const checkPatches = Effect.scoped(
    Effect.gen(function* () {
      const temp = yield* fs.makeTempDirectoryScoped({ prefix: "coop-patch-check-" });
      const copy = Effect.fnUntraced(function* (relative: string) {
        const dest = path.join(temp, relative);
        yield* fs.makeDirectory(path.dirname(dest), { recursive: true });
        yield* fs.copy(inRoot(relative), dest);
      });
      yield* copy("package.json");
      yield* copy("pnpm-workspace.yaml");
      for (const pkg of packages) yield* copy(`${pkg.dir}/package.json`);
      for (const extra of ["patches", ".pnpmfile.cjs"]) {
        if (yield* fs.exists(inRoot(extra))) yield* copy(extra);
      }
      const result = yield* vp(["install", "--lockfile-only", "--ignore-scripts"], temp);
      if (result.ok || !result.output.includes("ERR_PNPM_UNUSED_PATCH")) return result;
      return {
        ok: false,
        output:
          `${result.output}\nUnused dependency patches: remove each patch named above from ` +
          "patchedDependencies in pnpm-workspace.yaml and from patches/, " +
          "update it to the version the install resolves, " +
          "or pin the dependency that pulls it in to the patched version.",
      };
    }),
  ).pipe(Effect.catch((error) => Effect.succeed({ ok: false, output: error.message })));

  const filters = (names: ReadonlyArray<string>) => names.flatMap((name) => ["--filter", name]);
  const typecheckWorkers = Math.min(concurrency, affected.length);
  const command = (name: string, args: ReadonlyArray<string>) => ({ name, run: vp(args) });

  const steps: Array<Step<never>> = [
    ...(runPatchCheck ? [{ name: "unused patches", run: checkPatches }] : []),
    ...fileBatches(present).map((batch, i) =>
      command(`format ${i + 1}`, ["fmt", "--check", "--no-error-on-unmatched-pattern", ...batch]),
    ),
    ...fileBatches(code).map((batch, i) =>
      command(`lint ${i + 1}`, ["lint", "--no-error-on-unmatched-pattern", ...batch]),
    ),
    ...(runKnip
      ? knipPasses.map((args, index) => command(`knip ${index + 1}/${knipPasses.length}`, args))
      : []),
    ...(affected.length > 0
      ? [
          {
            // `effect-tsgo tsrs --noEmit` writes nothing another package reads, so dependency order
            // only made dependents wait: --parallel cut a contracts change from 13 s to 9 s.
            ...command(`typecheck (${affected.length} packages)`, [
              "run",
              "--cache",
              "--parallel",
              "--concurrency-limit",
              String(typecheckWorkers),
              ...filters(affected),
              "typecheck",
            ]),
            weight: typecheckWorkers,
          },
        ]
      : []),
    // From the repo root, the root vite.config.ts hands each file to its package's config.
    ...vitestBatches(vitestTests).map((files, index) => ({
      ...command(`test batch ${index + 1} (${files.length} files)`, [
        "test",
        "run",
        "--maxWorkers",
        String(concurrency),
        ...files,
      ]),
      weight: concurrency,
      serial: true,
    })),
    ...(nodeTests.length > 0
      ? [
          command(`node --test (${nodeTests.length} files)`, [
            "exec",
            "node",
            "--test",
            ...nodeTests,
          ]),
        ]
      : []),
    ...(compilerCases.length > 0
      ? [
          {
            ...command(`react compiler (${compilerCases.length} files)`, [
              "test",
              "run",
              compilerTest,
              "-t",
              compilerCases.join("|"),
            ]),
            serial: true,
          },
        ]
      : []),
  ];

  const fullOutput =
    Option.getOrElse(yield* Config.option(Config.String("CHECK_CHANGED_FULL_OUTPUT")), () => "") ===
    "1";
  const results = yield* runSteps(steps, { concurrency, timeoutSeconds, fullOutput });

  const summary = ["check:changed summary"];
  for (const result of results) {
    summary.push(`  ${result.outcome}  ${result.name}  ${result.time}`);
  }
  if (results.some((result) => result.outcome === "TIMEOUT")) {
    summary.push(
      `  TIMEOUT: ran past ${timeoutSeconds}s and was killed; this is not a check failure. ` +
        "Raise --timeout or lower --concurrency.",
    );
  }
  const ciOnly = Object.entries({
    "full test suites": outputs.test || outputs.test_web || outputs.test_server,
    build: outputs.build,
    rust: outputs.rust,
  }).flatMap(([job, runs]) => (runs ? [job] : []));
  if (ciOnly.length > 0) summary.push(`  CI also runs: ${ciOnly.join(", ")}`);
  if (!runPatchCheck) summary.push("  unused patch check skipped: no dependency files changed");
  if (!runKnip) summary.push("  knip skipped: no code or manifest changed");
  yield* Console.log(`\n${summary.join("\n")}`);

  if (results.some((result) => result.outcome !== "pass")) return false;
  if ((yield* inputKey) !== key) {
    yield* Console.log("  pass not cached: files changed during the run");
    return true;
  }
  // Write then rename, so a concurrent run never reads half a file.
  const temp = `${cachePath}.${process.pid}`;
  yield* Effect.gen(function* () {
    yield* fs.makeDirectory(path.dirname(cachePath), { recursive: true });
    yield* fs.writeFileString(temp, yield* encodeCacheEntry({ key, summary }));
    yield* fs.rename(temp, cachePath);
  }).pipe(Effect.catch((error) => Console.warn(`  pass not cached: ${error.message}`)));
  return true;
});

export const checkChangedCommand = Command.make(
  "check-changed",
  {
    ref: Argument.String("ref").pipe(
      Argument.withDescription("Compare against the merge base with this ref."),
      Argument.optional,
    ),
    concurrency: Flag.Int("concurrency").pipe(
      Flag.withDescription(
        "Budget of parallel steps and typecheck workers; also CHECK_CHANGED_CONCURRENCY. Defaults to one per two cores and per 6 GiB of available memory.",
      ),
      Flag.optional,
    ),
    timeout: Flag.Int("timeout").pipe(
      Flag.withDescription(
        "Seconds before a step is killed; also CHECK_CHANGED_TIMEOUT. Defaults to 900.",
      ),
      Flag.optional,
    ),
  },
  (input) =>
    checkChanged(input).pipe(
      Effect.catch((message) => Console.error(message).pipe(Effect.as(false))),
      // exitCode, not a failed exit: runMain calls process.exit() on failure, and
      // piped stdout is asynchronous on macOS, so it would cut off step output.
      Effect.flatMap((ok) =>
        Effect.sync(() => {
          if (!ok) process.exitCode = 1;
        }),
      ),
    ),
).pipe(Command.withDescription("Run CI's fast checks for this branch's changes."));

if (import.meta.main) {
  Command.run(checkChangedCommand, { version: "0.0.0" }).pipe(
    Effect.provide(NodeServices.layer),
    NodeRuntime.runMain,
  );
}
