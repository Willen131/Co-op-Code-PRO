import * as NodeOS from "node:os";
import * as NetService from "@coop-code/shared/Net";
import * as HostProcess from "@coop-code/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Hash from "effect/Hash";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
const BASE_SERVER_PORT = 3773;
export const BASE_WEB_PORT = 5733;
const MAX_HASH_OFFSET = 3000;
const MAX_PORT = 65535;
const DESKTOP_DEV_LOOPBACK_HOST = "127.0.0.1";
// Browsers block these ports before networking even when curl accepts them.
// https://fetch.spec.whatwg.org/#port-blocking
const FETCH_BAD_PORTS = new Set([
  0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102,
  103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465,
  512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993,
  995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668,
  6669, 6679, 6697, 10080,
]);
// Dev binds loopback; other interfaces cannot establish port availability.
const DEV_PORT_PROBE_HOSTS = ["127.0.0.1", "::1"] as const;
/** Only loopback and wildcard binds keep the loopback proxy target reachable. */
export function isProxiableBindHost(host: string): boolean {
  const normalized = host.trim();
  return (
    normalized === "" ||
    normalized === "localhost" ||
    normalized === "127.0.0.1" ||
    normalized === "::1" ||
    normalized === "[::1]" ||
    normalized === "0.0.0.0" ||
    normalized === "::" ||
    normalized === "[::]"
  );
}

export function sharedBackendTargetHost(host: string | undefined): string {
  const normalized = host?.trim() ?? "";
  if (normalized === "::1" || normalized === "[::1]") return "[::1]";
  if (normalized === "localhost") return "localhost";
  return "127.0.0.1";
}

export const DEFAULT_COOP_HOME = Effect.map(Effect.service(Path.Path), (path) =>
  path.join(NodeOS.homedir(), ".coop-code", "dev"),
);

export const DEV_RUNNER_MODES = ["dev", "dev:server", "dev:web", "dev:desktop"] as const;
export type DevMode = (typeof DEV_RUNNER_MODES)[number];
// Only backend ports honor --host/COOP_CODE_HOST; web ports stay loopback.
type PortAvailabilityCheck<R = never> = (
  port: number,
  role?: "server" | "web",
) => Effect.Effect<boolean, never, R>;

export function isBrowserAllowedPort(port: number): boolean {
  return !FETCH_BAD_PORTS.has(port);
}

export class DevRunnerInvalidPortOffsetError extends Schema.TaggedError<DevRunnerInvalidPortOffsetError>()(
  "DevRunnerInvalidPortOffsetError",
  {
    configKey: Schema.Literal("COOP_CODE_PORT_OFFSET"),
    portOffset: Schema.Number,
    minimum: Schema.Number,
  },
) {
  override get message(): string {
    return `${this.configKey} must be at least ${this.minimum}; received ${this.portOffset}.`;
  }
}

export class DevRunnerPortExhaustedError extends Schema.TaggedError<DevRunnerPortExhaustedError>()(
  "DevRunnerPortExhaustedError",
  {
    startOffset: Schema.Number,
    requireServerPort: Schema.Boolean,
    requireWebPort: Schema.Boolean,
    baseServerPort: Schema.Number,
    baseWebPort: Schema.Number,
    maximumPort: Schema.Number,
  },
) {
  override get message(): string {
    return `No required dev ports were available from offset ${this.startOffset} through maximum port ${this.maximumPort}.`;
  }
}

export function resolveOffset(config: {
  readonly portOffset: number | undefined;
  readonly devInstance: string | undefined;
  readonly worktreePath?: string | undefined;
}): Effect.Effect<
  { readonly offset: number; readonly source: string },
  DevRunnerInvalidPortOffsetError
> {
  if (config.portOffset !== undefined) {
    if (config.portOffset < 0) {
      return Effect.fail(
        new DevRunnerInvalidPortOffsetError({
          configKey: "COOP_CODE_PORT_OFFSET",
          portOffset: config.portOffset,
          minimum: 0,
        }),
      );
    }
    return Effect.succeed({
      offset: config.portOffset,
      source: `COOP_CODE_PORT_OFFSET=${config.portOffset}`,
    });
  }

  const seed = config.devInstance?.trim();
  if (seed) {
    if (/^\d+$/.test(seed)) {
      return Effect.succeed({
        offset: Number(seed),
        source: `numeric COOP_CODE_DEV_INSTANCE=${seed}`,
      });
    }

    const offset = ((Hash.string(seed) >>> 0) % MAX_HASH_OFFSET) + 1;
    return Effect.succeed({ offset, source: `hashed COOP_CODE_DEV_INSTANCE=${seed}` });
  }

  const worktreePath = config.worktreePath?.trim();
  if (worktreePath) {
    const offset = ((Hash.string(worktreePath) >>> 0) % MAX_HASH_OFFSET) + 1;
    return Effect.succeed({ offset, source: `worktree ${worktreePath}` });
  }

  return Effect.succeed({ offset: 0, source: "default ports" });
}

const resolveBaseDir = Effect.fn("dev-runner.resolveBaseDir")(function* (
  baseDir: string | undefined,
): Effect.fn.Return<string, never, Path.Path> {
  const path = yield* Path.Path;
  const configured = baseDir?.trim();

  if (configured === "~") {
    return yield* HostProcess.HomeDirectory;
  }
  if (configured?.startsWith("~/") || configured?.startsWith("~\\")) {
    return path.join(yield* HostProcess.HomeDirectory, configured.slice(2));
  }
  if (configured) {
    return path.resolve(configured);
  }

  return yield* DEFAULT_COOP_HOME;
});

interface CreateDevRunnerEnvInput {
  readonly mode: DevMode;
  readonly baseEnv: NodeJS.ProcessEnv;
  readonly serverOffset: number;
  readonly webOffset: number;
  readonly coopHome: string | undefined;
  readonly browser: boolean | undefined;
  readonly autoBootstrapProjectFromCwd: boolean | undefined;
  readonly logWebSocketEvents: boolean | undefined;
  readonly host: string | undefined;
  readonly port: number | undefined;
  readonly devUrl: URL | undefined;
}

export const createDevRunnerEnv = Effect.fn("dev-runner.createDevRunnerEnv")(function* ({
  mode,
  baseEnv,
  serverOffset,
  webOffset,
  coopHome,
  browser,
  autoBootstrapProjectFromCwd,
  logWebSocketEvents,
  host,
  port,
  devUrl,
}: CreateDevRunnerEnvInput): Effect.fn.Return<NodeJS.ProcessEnv, never, Path.Path> {
  const serverPort = port ?? BASE_SERVER_PORT + serverOffset;
  const webPort = BASE_WEB_PORT + webOffset;
  const configuredBaseDir = coopHome?.trim() || undefined;
  const resolvedBaseDir = yield* resolveBaseDir(configuredBaseDir);
  const isDesktopMode = mode === "dev:desktop";

  const output: NodeJS.ProcessEnv = {
    ...baseEnv,
    PORT: String(webPort),
    VITE_DEV_SERVER_URL:
      devUrl?.toString() ??
      `http://${isDesktopMode ? DESKTOP_DEV_LOOPBACK_HOST : "localhost"}:${webPort}`,
  };

  const path = yield* Path.Path;
  // The server stores an explicit home's state in userdata, which for ~/.coop-code is the live
  // install. Left implicit, dev state goes to ~/.coop-code/dev.
  const isLiveHome = resolvedBaseDir === path.join(yield* HostProcess.HomeDirectory, ".coop-code");
  if (configuredBaseDir !== undefined && !isLiveHome) {
    output.COOP_CODE_HOME = resolvedBaseDir;
  } else {
    delete output.COOP_CODE_HOME;
  }

  // Managed Coop service shells leak launcher variables that make dev servers fail version checks.
  // Dev-runner servers are never launcher-managed (serviceLauncherClient.ts resolveStartup).
  delete output.COOP_CODE_SERVICE_LAUNCHER_CONTEXT;
  delete output.COOP_CODE_BOOT_SERVICE_UNIT;

  // Each worktree has its own state, so a dev server would count as a new
  // install of the developer's real accounts. Set it explicitly to opt in.
  output.COOP_CODE_TELEMETRY_ENABLED = baseEnv.COOP_CODE_TELEMETRY_ENABLED ?? "false";

  output.COOP_CODE_PORT = String(serverPort);
  delete output.HOST;
  delete output.VITE_HTTP_URL;
  delete output.VITE_WS_URL;
  output.COOP_CODE_SINGLE_ORIGIN_DEV = "1";
  if (isDesktopMode) {
    delete output.COOP_CODE_MODE;
    delete output.COOP_CODE_NO_BROWSER;
    delete output.COOP_CODE_DEV_AUTH_TOKEN;
  }

  // Agent shells inherit the parent Co-op Code server's bind settings; only --host widens the dev server.
  delete output.COOP_CODE_LAN;
  if (!isDesktopMode && host !== undefined) {
    output.COOP_CODE_HOST = host;
  } else {
    delete output.COOP_CODE_HOST;
  }

  if (!isDesktopMode) {
    output.COOP_CODE_NO_BROWSER = browser === true ? "0" : "1";
  }

  if (autoBootstrapProjectFromCwd !== undefined) {
    output.COOP_CODE_AUTO_BOOTSTRAP_PROJECT_FROM_CWD = autoBootstrapProjectFromCwd ? "1" : "0";
  } else {
    delete output.COOP_CODE_AUTO_BOOTSTRAP_PROJECT_FROM_CWD;
  }

  if (logWebSocketEvents !== undefined) {
    output.COOP_CODE_LOG_WS_EVENTS = logWebSocketEvents ? "1" : "0";
  } else {
    delete output.COOP_CODE_LOG_WS_EVENTS;
  }

  if (mode === "dev") {
    output.COOP_CODE_MODE = "web";
    delete output.COOP_CODE_DESKTOP_WS_URL;
  }

  if (mode === "dev:server" || mode === "dev:web") {
    output.COOP_CODE_MODE = "web";
    delete output.COOP_CODE_DESKTOP_WS_URL;
  }

  if (isDesktopMode) {
    output.HOST = DESKTOP_DEV_LOOPBACK_HOST;
    delete output.COOP_CODE_DESKTOP_WS_URL;
  }

  return output;
});

function portPairForOffset(offset: number): {
  readonly serverPort: number;
  readonly webPort: number;
} {
  return {
    serverPort: BASE_SERVER_PORT + offset,
    webPort: BASE_WEB_PORT + offset,
  };
}

export const checkPortAvailabilityOnHosts = Effect.fn("dev-runner.checkPortAvailabilityOnHosts")(
  function* <R>(
    port: number,
    hosts: ReadonlyArray<string>,
    canListenOnHost: (port: number, host: string) => Effect.Effect<boolean, never, R>,
  ): Effect.fn.Return<boolean, never, R> {
    for (const host of hosts) {
      if (!(yield* canListenOnHost(port, host))) {
        return false;
      }
    }

    return true;
  },
);

export function devPortProbeHosts(configuredHost: string | undefined): ReadonlyArray<string> {
  const host = configuredHost?.trim();
  if (!host || DEV_PORT_PROBE_HOSTS.includes(host as (typeof DEV_PORT_PROBE_HOSTS)[number])) {
    return DEV_PORT_PROBE_HOSTS;
  }
  return [...DEV_PORT_PROBE_HOSTS, host];
}

export const makeDefaultCheckPortAvailability =
  (configuredHost: string | undefined): PortAvailabilityCheck<NetService.NetService> =>
  (port, role) =>
    Effect.gen(function* () {
      const net = yield* NetService.NetService;
      const hosts = role === "web" ? DEV_PORT_PROBE_HOSTS : devPortProbeHosts(configuredHost);
      return yield* checkPortAvailabilityOnHosts(port, hosts, (candidatePort, host) =>
        net.canListenOnHost(candidatePort, host),
      );
    });

const defaultCheckPortAvailability = makeDefaultCheckPortAvailability(undefined);

interface FindFirstAvailableOffsetInput<R = NetService.NetService> {
  readonly startOffset: number;
  readonly requireServerPort: boolean;
  readonly requireWebPort: boolean;
  readonly checkPortAvailability?: PortAvailabilityCheck<R>;
}

export const findFirstAvailableOffset = Effect.fn("dev-runner.findFirstAvailableOffset")(function* <
  R = NetService.NetService,
>({
  startOffset,
  requireServerPort,
  requireWebPort,
  checkPortAvailability,
}: FindFirstAvailableOffsetInput<R>): Effect.fn.Return<number, DevRunnerPortExhaustedError, R> {
  const checkPort = (checkPortAvailability ??
    defaultCheckPortAvailability) as PortAvailabilityCheck<R>;

  for (let candidate = startOffset; ; candidate += 1) {
    const { serverPort, webPort } = portPairForOffset(candidate);
    const serverPortOutOfRange = serverPort > MAX_PORT;
    const webPortOutOfRange = webPort > MAX_PORT;

    if (
      (requireServerPort && serverPortOutOfRange) ||
      (requireWebPort && webPortOutOfRange) ||
      (!requireServerPort && !requireWebPort && (serverPortOutOfRange || webPortOutOfRange))
    ) {
      break;
    }

    if (requireWebPort && !isBrowserAllowedPort(webPort)) {
      continue;
    }

    const checks: Array<Effect.Effect<boolean, never, R>> = [];
    if (requireServerPort) {
      checks.push(checkPort(serverPort, "server"));
    }
    if (requireWebPort) {
      checks.push(checkPort(webPort, "web"));
    }

    if (checks.length === 0) {
      return candidate;
    }

    const availability = yield* Effect.all(checks);
    if (availability.every(Boolean)) {
      return candidate;
    }
  }

  return yield* new DevRunnerPortExhaustedError({
    startOffset,
    requireServerPort,
    requireWebPort,
    baseServerPort: BASE_SERVER_PORT,
    baseWebPort: BASE_WEB_PORT,
    maximumPort: MAX_PORT,
  });
});

interface ResolveModePortOffsetsInput<R = NetService.NetService> {
  readonly mode: DevMode;
  readonly startOffset: number;
  readonly hasExplicitServerPort: boolean;
  readonly hasExplicitDevUrl: boolean;
  readonly checkPortAvailability?: PortAvailabilityCheck<R>;
}

export const resolveModePortOffsets = Effect.fn("dev-runner.resolveModePortOffsets")(function* <
  R = NetService.NetService,
>({
  mode,
  startOffset,
  hasExplicitServerPort,
  hasExplicitDevUrl,
  checkPortAvailability,
}: ResolveModePortOffsetsInput<R>): Effect.fn.Return<
  { readonly serverOffset: number; readonly webOffset: number },
  DevRunnerPortExhaustedError,
  R
> {
  const checkPort = (checkPortAvailability ??
    defaultCheckPortAvailability) as PortAvailabilityCheck<R>;

  if (mode === "dev:web") {
    if (hasExplicitDevUrl) {
      return { serverOffset: startOffset, webOffset: startOffset };
    }

    const webOffset = yield* findFirstAvailableOffset({
      startOffset,
      requireServerPort: false,
      requireWebPort: true,
      checkPortAvailability: checkPort,
    });
    return { serverOffset: startOffset, webOffset };
  }

  if (mode === "dev:server") {
    if (hasExplicitServerPort) {
      return { serverOffset: startOffset, webOffset: startOffset };
    }

    const serverOffset = yield* findFirstAvailableOffset({
      startOffset,
      requireServerPort: true,
      requireWebPort: false,
      checkPortAvailability: checkPort,
    });
    return { serverOffset, webOffset: serverOffset };
  }

  const sharedOffset = yield* findFirstAvailableOffset({
    startOffset,
    requireServerPort: !hasExplicitServerPort,
    requireWebPort: !hasExplicitDevUrl,
    checkPortAvailability: checkPort,
  });

  return { serverOffset: sharedOffset, webOffset: sharedOffset };
});
