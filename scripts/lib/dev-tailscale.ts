import { NetService } from "@coop-code/shared/Net";
import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";
import * as Schema from "effect/Schema";
import { ChildProcess } from "effect/process";

export type TailscaleStderrDiagnostic =
  | "permission-denied"
  | "no-existing-handler"
  | "not-running"
  | "not-logged-in"
  | "unsupported-target"
  | "unknown";
export type TailscaleCommandError =
  | { _tag: "TailscaleCommandExitError"; stderrDiagnostic: TailscaleStderrDiagnostic }
  | { _tag: "TailscaleSpawnError" };
export type TailscaleServeHttpsDisabledError = { _tag: "TailscaleServeHttpsDisabledError" };

function diagnostic(stderr: string): TailscaleStderrDiagnostic {
  if (/handler does not exist/i.test(stderr)) return "no-existing-handler";
  if (/permission denied|access denied/i.test(stderr)) return "permission-denied";
  if (/not logged in/i.test(stderr)) return "not-logged-in";
  if (/not running/i.test(stderr)) return "not-running";
  if (/only localhost/i.test(stderr)) return "unsupported-target";
  return "unknown";
}

const run = Effect.fn("dev.tailscale")(
  function* (args: string[]) {
    const child = yield* ChildProcess.make("tailscale", args, {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    const [code, stdout, stderr] = yield* Effect.all(
      [
        child.exitCode,
        Stream.mkString(Stream.decodeText(child.stdout)),
        Stream.mkString(Stream.decodeText(child.stderr)),
      ],
      { concurrency: "unbounded" },
    );
    return { code, stdout, stderr };
  },
  Effect.scoped,
  Effect.mapError(() => ({ _tag: "TailscaleSpawnError" }) as const),
  Effect.flatMap(({ code, stdout, stderr }) =>
    code === 0
      ? Effect.succeed(stdout)
      : Effect.fail({
          _tag: "TailscaleCommandExitError",
          stderrDiagnostic: diagnostic(stderr),
        } as const),
  ),
);

const invalid = { _tag: "TailscaleStatusParseError" } as const;
const handler = Schema.Struct({ Proxy: Schema.optional(Schema.String) });
const site = Schema.Struct({ Handlers: Schema.optional(Schema.Record(Schema.String, handler)) });
const decode = Schema.decodeUnknownEffect(
  Schema.fromJsonString(
    Schema.Struct({
      Self: Schema.optional(Schema.Struct({ DNSName: Schema.optional(Schema.String) })),
      Web: Schema.optional(Schema.Record(Schema.String, site)),
    }),
  ),
);
const status = (args: string[]) =>
  run([...args, "status", "--json"]).pipe(
    Effect.flatMap((text) => decode(text).pipe(Effect.mapError(() => invalid))),
  );

export const readTailscaleStatus = status([]).pipe(
  Effect.map(({ Self }) => ({
    magicDnsName:
      typeof Self?.DNSName === "string" ? Self.DNSName.replace(/\.$/u, "") || null : null,
  })),
);
export const readTailscaleServeRootHolder = Effect.fn("dev.serveHolder")(function* (
  port: number,
  target: { host: string; port: number },
) {
  const { Web } = yield* status(["serve"]);
  const net = yield* NetService;
  for (const [key, site] of Object.entries(Web ?? {})) {
    if (!key.endsWith(`:${port}`)) continue;
    const root = site?.Handlers?.["/"];
    if (!root) continue;
    if (!root.Proxy || !URL.canParse(root.Proxy)) return "other";
    const url = new URL(root.Proxy);
    const host = url.hostname.replace(/^\[|\]$/gu, "");
    if (url.protocol !== "http:" || !["127.0.0.1", "localhost", "::1"].includes(host))
      return "other";
    const existing = Number(url.port || 80);
    if (host === target.host && existing === target.port) continue;
    if (yield* net.hasListenerOnHost(existing, host)) return "other";
  }
  return "available";
});
export const disableTailscaleServe = ({ servePort }: { servePort: number }) =>
  run(["serve", `--https=${servePort}`, "--set-path=/", "off"]);
export const ensureTailscaleServe = ({
  servePort,
  localHost,
  localPort,
}: {
  servePort: number;
  localHost: string;
  localPort: number;
}) => run(["serve", "--bg", `--https=${servePort}`, `http://${localHost}:${localPort}`]);
export const buildTailscaleHttpsBaseUrl = ({
  magicDnsName,
  servePort,
}: {
  magicDnsName: string;
  servePort: number;
}) => new URL(`https://${magicDnsName}:${servePort}/`).href;
