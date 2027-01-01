#!/usr/bin/env node

import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as NetService from "@coop-code/shared/Net";
import { resolveGitWorktreePath, resolveWorktreeCoopHome } from "@coop-code/shared/devHome";
import * as HostProcess from "@coop-code/shared/HostProcess";
import { resolveSpawnCommand } from "@coop-code/shared/shell";
import * as Config from "effect/Config";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import { Argument, Command, Flag } from "effect/cli";
import { ChildProcess } from "effect/process";

import { defaultDevMemoryLimitBytes, enforceDevMemoryLimit } from "./lib/dev-memory-limit.ts";
import { type DevShareError, shareDevServer, unshareDevServer } from "./lib/dev-share.ts";
import { loadRepoEnv } from "./lib/public-config.ts";

Object.assign(process.env, loadRepoEnv());

import {
  BASE_WEB_PORT,
  DEV_RUNNER_MODES,
  type DevMode,
  DEFAULT_COOP_HOME,
  createDevRunnerEnv,
  resolveModePortOffsets,
  resolveOffset,
  makeDefaultCheckPortAvailability,
  isProxiableBindHost,
  sharedBackendTargetHost,
} from "./lib/dev-ports.ts";
export class DevRunnerConfigurationError extends Schema.TaggedError<DevRunnerConfigurationError>()(
  "DevRunnerConfigurationError",
  {
    configKeys: Schema.Array(Schema.String),
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    return `Failed to read dev-runner configuration: ${this.configKeys.join(", ")}.`;
  }
}

export class DevRunnerProcessError extends Schema.TaggedError<DevRunnerProcessError>()(
  "DevRunnerProcessError",
  {
    operation: Schema.Literals(["spawn", "wait-for-exit"]),
    mode: Schema.Literals(["dev", "dev:server", "dev:web", "dev:desktop"]),
    executable: Schema.Literals(["vp", "cargo"]),
    argumentCount: Schema.Number,
    shell: Schema.Boolean,
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    return `Dev-runner process operation "${this.operation}" failed for mode "${this.mode}".`;
  }
}

export class DevRunnerProcessExitError extends Schema.TaggedError<DevRunnerProcessExitError>()(
  "DevRunnerProcessExitError",
  {
    mode: Schema.Literals(["dev", "dev:server", "dev:web", "dev:desktop"]),
    executable: Schema.Literals(["vp", "cargo"]),
    argumentCount: Schema.Number,
    shell: Schema.Boolean,
    exitCode: Schema.Number,
  },
) {
  override get message(): string {
    return `Dev-runner process exited with code ${this.exitCode} in mode "${this.mode}".`;
  }
}

export class DevRunnerHostNotProxiableError extends Schema.TaggedError<DevRunnerHostNotProxiableError>()(
  "DevRunnerHostNotProxiableError",
  {
    mode: Schema.Literals(["dev", "dev:web"]),
    host: Schema.String,
  },
) {
  override get message(): string {
    return `--host ${this.host} cannot be combined with ${this.mode}: single-origin browser dev proxies the backend at localhost, and a backend bound only to ${this.host} leaves localhost unanswered, so every proxied request fails. Use a wildcard (0.0.0.0 or ::) to serve that interface and loopback together, or --share for remote access.`;
  }
}

export class DevRunnerBuiltNeedsShareError extends Schema.TaggedError<DevRunnerBuiltNeedsShareError>()(
  "DevRunnerBuiltNeedsShareError",
  {
    mode: Schema.Literals(["dev", "dev:server", "dev:web", "dev:desktop"]),
  },
) {
  override get message(): string {
    return `--built only works with \`dev --share\` (got ${this.mode}${this.mode === "dev" ? " without --share" : ""}): the backend serves the built client on the tailnet URL.`;
  }
}

const optionalStringConfig = (name: string): Config.Config<string | undefined> =>
  Config.String(name).pipe(
    Config.option,
    Config.map((value) => Option.getOrUndefined(value)),
  );
const optionalBooleanConfig = (name: string): Config.Config<boolean | undefined> =>
  Config.Boolean(name).pipe(
    Config.option,
    Config.map((value) => Option.getOrUndefined(value)),
  );
const optionalIntegerConfig = (name: string): Config.Config<number | undefined> =>
  Config.Int(name).pipe(
    Config.option,
    Config.map((value) => Option.getOrUndefined(value)),
  );
const OffsetConfig = Config.all({
  portOffset: optionalIntegerConfig("COOP_CODE_PORT_OFFSET"),
  devInstance: optionalStringConfig("COOP_CODE_DEV_INSTANCE"),
});

/** Best effort: a failed first-start step warns, and dev still starts. */
const runRepoScript = Effect.fn("dev-runner.runRepoScript")(function* (
  script: string,
  args: ReadonlyArray<string>,
  env: NodeJS.ProcessEnv,
) {
  const path = yield* Path.Path;
  const repoRoot = path.dirname(import.meta.dirname);
  const exitCode = yield* ChildProcess.make(
    yield* HostProcess.ExecutablePath,
    [path.join(repoRoot, script), ...args],
    { cwd: repoRoot, stdin: "ignore", stdout: "inherit", stderr: "inherit", env, extendEnv: false },
  ).pipe(
    Effect.flatMap((child) => child.exitCode),
    Effect.scoped,
    Effect.orElseSucceed(() => -1),
  );
  if (exitCode !== 0) {
    yield* Effect.logWarning(`[dev-runner] ${script} failed; starting anyway.`);
  }
});

const warmWeb = Effect.fn("dev-runner.warmWeb")(function* (env: NodeJS.ProcessEnv) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const metadata = path.join(
    import.meta.dirname,
    "../apps/web/node_modules/.vite/deps/_metadata.json",
  );
  if (!(yield* fs.exists(metadata).pipe(Effect.orElseSucceed(() => false)))) {
    yield* runRepoScript("apps/web/scripts/warm-dep-cache.ts", [], env);
  }
});

interface DevRunnerCliInput {
  readonly mode: DevMode;
  readonly coopHome: string | undefined;
  readonly browser: boolean | undefined;
  readonly autoBootstrapProjectFromCwd: boolean | undefined;
  readonly logWebSocketEvents: boolean | undefined;
  readonly host: string | undefined;
  readonly port: number | undefined;
  readonly devUrl: URL | undefined;
  readonly dryRun: boolean;
  readonly share: boolean;
  readonly seed?: boolean | undefined;
  readonly built: boolean;
  readonly memoryLimitGb?: number | undefined;
  readonly runArgs: ReadonlyArray<string>;
}

export const runDevRunnerWithInput = Effect.fn("dev-runner.runDevRunnerWithInput")(function* (
  input: DevRunnerCliInput,
) {
  const { portOffset, devInstance } = yield* OffsetConfig.pipe(
    Effect.mapError(
      (cause) =>
        new DevRunnerConfigurationError({
          configKeys: ["COOP_CODE_PORT_OFFSET", "COOP_CODE_DEV_INSTANCE"],
          cause,
        }),
    ),
  );

  if (
    (input.mode === "dev" || input.mode === "dev:web") &&
    input.host !== undefined &&
    !isProxiableBindHost(input.host)
  ) {
    return yield* new DevRunnerHostNotProxiableError({ mode: input.mode, host: input.host });
  }

  if (input.built && (input.mode !== "dev" || !input.share)) {
    return yield* new DevRunnerBuiltNeedsShareError({ mode: input.mode });
  }

  const worktreePath = yield* resolveGitWorktreePath(yield* HostProcess.WorkingDirectory);

  const { offset, source } = yield* resolveOffset({
    portOffset,
    devInstance,
    worktreePath,
  });

  const { serverOffset, webOffset } = yield* resolveModePortOffsets({
    mode: input.mode,
    startOffset: offset,
    hasExplicitServerPort: input.port !== undefined,
    hasExplicitDevUrl: input.devUrl !== undefined,
    checkPortAvailability: makeDefaultCheckPortAvailability(input.host),
  });

  const hostEnvironment = yield* HostProcess.Environment;
  // A dev server started inside a worktree defaults to that worktree's own
  // (gitignored) `.coop-code` — see @coop-code/shared/devHome for why this must
  // outrank an ambient COOP_CODE_HOME. `--home-dir` still wins.
  const worktreeHome = yield* resolveWorktreeCoopHome(yield* HostProcess.WorkingDirectory);
  // Trim before choosing: `--home-dir ""` is not a selection, and treating it
  // as one would skip the worktree default and land on the shared home —
  // exactly the outcome this precedence exists to prevent.
  const resolvedCoopHome =
    (input.coopHome?.trim() || undefined) ??
    worktreeHome ??
    (hostEnvironment.COOP_CODE_HOME?.trim() || undefined);
  const env = yield* createDevRunnerEnv({
    mode: input.mode,
    baseEnv: hostEnvironment,
    serverOffset,
    webOffset,
    coopHome: resolvedCoopHome,
    browser: input.browser,
    autoBootstrapProjectFromCwd: input.autoBootstrapProjectFromCwd,
    logWebSocketEvents: input.logWebSocketEvents,
    host: input.host,
    port: input.port,
    devUrl: input.devUrl,
  });

  const selectionSuffix =
    serverOffset !== offset || webOffset !== offset
      ? ` selectedOffset(server=${serverOffset},web=${webOffset})`
      : "";
  const baseDir = env.COOP_CODE_HOME ?? (yield* DEFAULT_COOP_HOME);

  yield* Effect.logInfo(
    `[dev-runner] mode=${input.mode} source=${source}${selectionSuffix} serverPort=${String(env.COOP_CODE_PORT)} webPort=${String(env.PORT)} baseDir=${baseDir}`,
  );

  // Before the share block: --dry-run only resolves and prints. Sharing would
  // replace, then tear down, whatever mapping the port already had — a
  // surprising side effect from a command documented as inert.
  if (input.dryRun) {
    return;
  }

  const sharedWebPort = BASE_WEB_PORT + webOffset;
  let built = false;
  if (input.share) {
    if (input.mode === "dev:server") {
      yield* Effect.logInfo("[dev-runner] --share has no effect for dev:server (no web server).");
    } else if (input.mode === "dev:desktop") {
      yield* Effect.logWarning(
        "[dev-runner] --share is not supported for dev:desktop (the renderer is pinned to loopback). Use `dev`, which runs the whole browser stack.",
      );
    } else {
      // acquireRelease, not share-then-addFinalizer: the mapping outlives this
      // process (and reboots), so the cleanup has to be registered atomically
      // with creating it. An interrupt landing in between would otherwise
      // leave a mapping pointing at a port nothing is listening on.
      const shared = yield* Effect.acquireRelease(
        shareDevServer({
          webPort: sharedWebPort,
          // The backend binds 127.0.0.1 unless --host changes it. A wildcard
          // still answers there; `--host ::1` binds only the IPv6 loopback, and
          // `localhost` binds whichever loopback Node resolves first.
          ...(input.built
            ? {
                localTarget: {
                  port: Number(env.COOP_CODE_PORT),
                  host: sharedBackendTargetHost(input.host),
                },
              }
            : {}),
        }),
        () =>
          unshareDevServer(sharedWebPort).pipe(
            Effect.flatMap((result) =>
              result.cleared
                ? Effect.void
                : Effect.logWarning(
                    `[dev-runner] could not remove the tailnet mapping for port ${String(sharedWebPort)}${
                      result.explanation ? `: ${result.explanation}` : ""
                    }. Remove it with \`tailscale serve --https=${String(sharedWebPort)} --set-path=/ off\`.`,
                  ),
            ),
          ),
      ).pipe(
        Effect.tapError((error: DevShareError) =>
          Effect.logWarning(
            `[dev-runner] could not share on the tailnet: ${error.message}${
              error.hint ? ` — ${error.hint}` : ""
            }`,
          ),
        ),
        Effect.option,
        Effect.map(Option.getOrUndefined),
      );

      if (shared) {
        // The app is reached from the tailnet origin. Vite already allows
        // *.ts.net hosts; the backend needs the origin for credentialed
        // requests that bypass the proxy (desktop renderer, direct calls).
        env.COOP_CODE_DEV_ALLOWED_ORIGINS = [
          env.COOP_CODE_DEV_ALLOWED_ORIGINS,
          new URL(shared.url).origin,
        ]
          .filter((entry) => entry && entry.length > 0)
          .join(",");
        if (input.devUrl === undefined) {
          env.VITE_DEV_SERVER_URL = shared.url;
        }
        if (input.built) {
          built = true;
          env.COOP_CODE_BUILT_DEV = "1";
        } else if (env.COOP_CODE_BUNDLED_DEV === undefined) {
          // A shared origin serves a remote browser, where unbundled dev's
          // per-module requests each pay a tailnet round trip — a cold module
          // graph takes minutes to first paint. Bundled dev collapses that to a
          // few chunk requests.
          env.COOP_CODE_BUNDLED_DEV = "1";
        }
        yield* Effect.logInfo(`[dev-runner] shared on tailnet: ${shared.url}`);
      } else if (input.built) {
        yield* Effect.logWarning(
          "[dev-runner] --built needs the tailnet share; running the Vite dev server instead.",
        );
      }
    }
  }

  env.COOP_CODE_HOME = baseDir;
  const run = Effect.fn("dev-runner.run")(function* (executable: "vp" | "cargo", args: string[]) {
    const spawnCommand = yield* resolveSpawnCommand(executable, args, { env });
    const processContext = {
      mode: input.mode,
      executable,
      argumentCount: args.length,
      shell: spawnCommand.shell,
    } as const;
    const child = yield* ChildProcess.make(spawnCommand.command, spawnCommand.args, {
      stdin: "inherit",
      stdout: "inherit",
      stderr: "inherit",
      env,
      extendEnv: false,
      shell: spawnCommand.shell,
      // Its own process group: teardown signals the whole group, because vp
      // does not pass SIGTERM on to Vite and the server.
      detached: true,
      forceKillAfter: "1500 millis",
    }).pipe(
      Effect.mapError(
        (cause) =>
          new DevRunnerProcessError({
            ...processContext,
            operation: "spawn",
            cause,
          }),
      ),
    );

    const memoryLimitBytes =
      input.memoryLimitGb === undefined
        ? defaultDevMemoryLimitBytes()
        : input.memoryLimitGb * 1024 ** 3;
    const exitCode = yield* child.exitCode.pipe(
      Effect.mapError(
        (cause) =>
          new DevRunnerProcessError({
            ...processContext,
            operation: "wait-for-exit",
            cause,
          }),
      ),
      Effect.raceFirst(enforceDevMemoryLimit(memoryLimitBytes)),
    );
    if (exitCode !== 0) {
      return yield* new DevRunnerProcessExitError({
        ...processContext,
        exitCode,
      });
    }
  });
  const common = ["--home-dir", baseDir, "--port", String(env.COOP_CODE_PORT)];
  const web = ["run", "--filter=@coop-code/web"];
  const assets = (yield* Path.Path).resolve(import.meta.dirname, "../apps/web/dist");
  if (input.mode === "dev:desktop") {
    yield* run("vp", [...web, "build"]);
    yield* run("cargo", ["build", "--locked", "-p", "coop-server"]);
    return yield* run("cargo", [
      "run",
      "--locked",
      "-p",
      "coop-desktop",
      "--bin",
      "coop-desktop",
      "--",
      ...common,
      "--app-id",
      `coop-dev-${env.COOP_CODE_PORT}`,
      "--assets-dir",
      assets,
      ...input.runArgs,
    ]);
  }
  const server = [
    "run",
    "--locked",
    "-p",
    "coop-server",
    "--bin",
    "coop-server",
    "--",
    "serve",
    ...common,
    "--host",
    env.COOP_CODE_HOST === "localhost"
      ? "127.0.0.1"
      : env.COOP_CODE_HOST?.replace(/^\[|\]$/gu, "") || "127.0.0.1",
    ...(input.seed === false ? ["--no-seed"] : []),
    ...(built ? ["--static-assets-dir", assets] : []),
  ];
  if (input.mode === "dev:server") return yield* run("cargo", [...server, ...input.runArgs]);
  if (built) yield* run("vp", [...web, "build"]);
  else yield* warmWeb(env);
  const vite = run("vp", [...web, built ? "dev:built" : "dev", ...input.runArgs]);
  if (input.mode === "dev:web") return yield* vite;
  yield* Effect.raceFirst(run("cargo", server), vite);
});

const NonNegativeInt = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0));

const devRunnerCli = Command.make("dev-runner", {
  mode: Argument.Literals("mode", DEV_RUNNER_MODES).pipe(
    Argument.withDescription("Development mode to run."),
  ),
  coopHome: Flag.String("home-dir").pipe(
    Flag.withDescription(
      "Explicit Co-op Code data directory; runtime state is stored under userdata (equivalent to COOP_CODE_HOME). Inside a git worktree this defaults to that worktree's own .coop-code so dev state stays off the shared home.",
    ),
    Flag.optional,
    Flag.map(Option.getOrUndefined),
  ),
  browser: Flag.Boolean("browser").pipe(
    Flag.withDescription("Open a browser automatically (disabled by default for web dev)."),
    Flag.withDefault(false),
  ),
  autoBootstrapProjectFromCwd: Flag.Boolean("auto-bootstrap-project-from-cwd").pipe(
    Flag.withDescription(
      "Auto-bootstrap toggle (equivalent to COOP_CODE_AUTO_BOOTSTRAP_PROJECT_FROM_CWD).",
    ),
    Flag.withFallbackConfig(optionalBooleanConfig("COOP_CODE_AUTO_BOOTSTRAP_PROJECT_FROM_CWD")),
  ),
  logWebSocketEvents: Flag.Boolean("log-websocket-events").pipe(
    Flag.withDescription("WebSocket event logging toggle (equivalent to COOP_CODE_LOG_WS_EVENTS)."),
    Flag.withAlias("log-ws-events"),
    Flag.withFallbackConfig(optionalBooleanConfig("COOP_CODE_LOG_WS_EVENTS")),
  ),
  host: Flag.String("host").pipe(
    Flag.withDescription(
      "Server host/interface override (forwards to COOP_CODE_HOST). Ambient COOP_CODE_HOST is ignored: agent shells inherit it from the Co-op Code server that spawned them.",
    ),
    Flag.optional,
    Flag.map(Option.getOrUndefined),
  ),
  port: Flag.Int("port").pipe(
    Flag.withSchema(Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 65535 }))),
    Flag.withDescription(
      "Server port override (forwards to COOP_CODE_PORT). Ambient COOP_CODE_PORT is ignored: agent shells inherit it from the Co-op Code server that spawned them.",
    ),
    Flag.optional,
    Flag.map(Option.getOrUndefined),
  ),
  devUrl: Flag.String("dev-url").pipe(
    Flag.withSchema(Schema.URLFromString),
    Flag.withDescription(
      "Explicit web dev URL override (forwards to VITE_DEV_SERVER_URL). Ambient VITE_DEV_SERVER_URL values are ignored so a parent dev app cannot redirect the child runner.",
    ),
    Flag.optional,
    Flag.map(Option.getOrUndefined),
  ),
  dryRun: Flag.Boolean("dry-run").pipe(
    Flag.withDescription("Resolve mode/ports/env and print, but do not spawn Vite+."),
    Flag.withDefault(false),
  ),
  share: Flag.Boolean("share").pipe(
    Flag.withDescription(
      "Publish the web dev server on this machine's tailnet over HTTPS (via `tailscale serve`) and print the pairing URL for it. Removed again on exit.",
    ),
    Flag.withDefault(false),
  ),
  seed: Flag.Boolean("seed").pipe(
    Flag.withDescription("Forward --no-seed to the native server when disabled."),
    Flag.withFallbackConfig(optionalBooleanConfig("COOP_CODE_DEV_SEED")),
  ),
  built: Flag.Boolean("built").pipe(
    Flag.withDescription(
      "With --share: serve a production web build from the backend instead of the Vite dev server. Rebuilds on change, no HMR, much smaller remote loads.",
    ),
    Flag.withDefault(false),
  ),
  memoryLimitGb: Flag.Int("memory-limit-gb").pipe(
    Flag.withSchema(NonNegativeInt),
    Flag.withDescription(
      "Stop the dev server when it and its child processes use more than this many GiB of RAM plus swap (equivalent to COOP_CODE_DEV_MEMORY_LIMIT_GB). Defaults to half of RAM, at most 16. 0 turns it off. Linux only.",
    ),
    Flag.withFallbackConfig(
      Config.schema(NonNegativeInt, "COOP_CODE_DEV_MEMORY_LIMIT_GB").pipe(
        Config.option,
        Config.map(Option.getOrUndefined),
      ),
    ),
  ),
  runArgs: Argument.String("run-arg").pipe(
    Argument.withDescription("Additional Vite+ run args (pass after `--`)."),
    Argument.variadic(),
  ),
}).pipe(
  Command.withDescription("Run monorepo development modes with deterministic port/env wiring."),
  Command.withHandler((input) => runDevRunnerWithInput(input)),
);

const cliRuntimeLayer = Layer.mergeAll(
  Logger.layer([Logger.consolePretty()]),
  NodeServices.layer,
  NetService.layer,
);

if (import.meta.main) {
  // runMain interrupts (running finalizers such as the --share unmapping) only
  // on SIGINT/SIGTERM; a closed terminal or dropped SSH session sends SIGHUP.
  process.on("SIGHUP", () => process.kill(process.pid, "SIGTERM"));
  Command.run(devRunnerCli, { version: "0.0.0" }).pipe(
    Effect.scoped,
    Effect.provide(cliRuntimeLayer),
    NodeRuntime.runMain,
  );
}
