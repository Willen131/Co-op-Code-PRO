import * as Schema from "effect/Schema";
import { AuthSessionId } from "./baseSchemas.ts";

export const MOBILE_ACCESS_CONTROL_PATH = "/api/desktop/mobile-access";
export const MOBILE_ACCESS_SUBJECT = "mobile-access";

export const MOBILE_ACCESS_ORIGIN_PATTERN = /^https:\/\/[a-z0-9-]+\.[a-z0-9-]+\.ts\.net$/u;

export const MOBILE_FILES_PATH = "/api/mobile/files";
export const MobileFileError = Schema.Struct({
  code: Schema.Literals([
    "outside_shared_roots",
    "blocked_private_file",
    "too_large",
    "not_found",
    "unauthorized",
    "invalid_request",
    "file_changed",
    "unavailable",
  ]),
});
export type MobileFileError = typeof MobileFileError.Type;
export const MOBILE_DELEGATION_PATH = "/api/mobile/api-delegation";
export const MobileFileMode = Schema.Literals(["project", "folders", "global"]);
export type MobileFileMode = typeof MobileFileMode.Type;
const mobileFileLocation = {
  root: Schema.optionalKey(Schema.String),
  path: Schema.optionalKey(Schema.String),
};
export const MobileLocatedFile = Schema.Struct({
  root: Schema.String,
  path: Schema.String,
  directory: Schema.Boolean,
});
export const MobileFileRequest = Schema.Union([
  Schema.Struct({ action: Schema.Literal("locate"), path: Schema.NonEmptyString }),
  Schema.Struct({
    ...mobileFileLocation,
    action: Schema.Literals(["roots", "list", "read", "stat"]),
  }),
  Schema.Struct({
    ...mobileFileLocation,
    action: Schema.Literal("chunk"),
    offset: Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
    length: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 1024 * 1024 })),
    revision: Schema.NonEmptyString,
  }),
]);
export const MobileFileEntries = Schema.Struct({
  entries: Schema.Array(Schema.Struct({ name: Schema.String, directory: Schema.Boolean })),
});
const mobileTarget = { target: Schema.optionalKey(Schema.Never) };
export const MobileAccessCommand = Schema.Union([
  Schema.Struct({
    ...mobileTarget,
    action: Schema.Literals([
      "status",
      "detect",
      "enable",
      "disable",
      "pair",
      "revokeAll",
      "shutdown",
    ]),
  }),
  Schema.Struct({
    ...mobileTarget,
    action: Schema.Literal("project"),
    path: Schema.NullOr(Schema.String),
  }),
  Schema.Struct({ ...mobileTarget, action: Schema.Literal("fileMode"), mode: MobileFileMode }),
  Schema.Struct({
    ...mobileTarget,
    action: Schema.Literals(["addFolder", "removeFolder"]),
    path: Schema.NonEmptyString,
  }),
  Schema.Struct({ ...mobileTarget, action: Schema.Literal("autoClose"), enabled: Schema.Boolean }),
  Schema.Struct({ ...mobileTarget, action: Schema.Literal("revoke"), sessionId: AuthSessionId }),
]);
export type MobileAccessCommand = typeof MobileAccessCommand.Type;

export const MobileAccessState = Schema.Struct({
  ...mobileTarget,
  fileMode: Schema.optionalKey(MobileFileMode),
  folders: Schema.optionalKey(Schema.Array(Schema.String)),
  project: Schema.optionalKey(Schema.NullOr(Schema.String)),
  enabled: Schema.Boolean,
  autoClose: Schema.Boolean,
  origin: Schema.NullOr(Schema.String),
  status: Schema.Literals([
    "unchecked",
    "unsupported",
    "notInstalled",
    "offline",
    "magicDns",
    "https",
    "identity",
    "available",
    "portInUse",
    "publicPort",
    "checkFailed",
  ]),
  mapped: Schema.Boolean,
  problem: Schema.optionalKey(Schema.Literals(["serveFailed", "cleanupFailed", "requestFailed"])),
  devices: Schema.Array(
    Schema.Struct({
      sessionId: AuthSessionId,
      name: Schema.String,
      issuedAt: Schema.Number,
      lastActiveAt: Schema.NullOr(Schema.Number),
      connected: Schema.Boolean,
    }),
  ),
  pairing: Schema.optionalKey(Schema.Struct({ url: Schema.String, expiresAt: Schema.Number })),
});
export type MobileAccessState = typeof MobileAccessState.Type;

export const GeminiMcpAccessLevel = Schema.Literals([
  "approval-required",
  "auto-accept-edits",
  "auto",
  "full-access",
  "read-only",
]);
export type GeminiMcpAccessLevel = typeof GeminiMcpAccessLevel.Type;
const GeminiPort = Schema.Literals([8443, 10000]);
const GeminiMode = Schema.Literals(["projects", "folders"]);
const GeminiCheck = Schema.Literals([
  "unchecked",
  "ready",
  "disabled",
  "notInstalled",
  "offline",
  "magicDns",
  "https",
  "portInUse",
  "failed",
  "empty",
]);
export const GeminiMcpHealthChecks = Schema.Struct({
  listener: GeminiCheck,
  tailscale: GeminiCheck,
  funnel: GeminiCheck,
  https: GeminiCheck,
  workspace: GeminiCheck,
});
export type GeminiMcpHealthChecks = typeof GeminiMcpHealthChecks.Type;
export const GeminiMcpToolCallLogEntry = Schema.Struct({
  id: Schema.Int,
  timestampMs: Schema.Int,
  toolName: Schema.String,
  outcome: Schema.Literals(["ok", "denied", "invalid", "error"]),
  durationMs: Schema.Int,
  responseBytes: Schema.Int,
  truncated: Schema.Boolean,
  summary: Schema.String,
});
export type GeminiMcpToolCallLogEntry = typeof GeminiMcpToolCallLogEntry.Type;
const geminiTarget = { target: Schema.Literal("geminiMcp") };
export const GeminiMcpAccessCommand = Schema.Union([
  Schema.Struct({
    ...geminiTarget,
    action: Schema.Literals(["status", "detect", "revokeAll", "clearLogs"]),
  }),
  Schema.Struct({
    ...geminiTarget,
    action: Schema.Literal("revokeClient"),
    clientId: Schema.NonEmptyString,
  }),
  Schema.Struct({
    ...geminiTarget,
    action: Schema.Literal("autoConfigure"),
    port: Schema.optionalKey(GeminiPort),
  }),
  Schema.Struct({
    ...geminiTarget,
    action: Schema.Literals(["setListener", "setAutoClose"]),
    enabled: Schema.Boolean,
  }),
  Schema.Struct({
    ...geminiTarget,
    action: Schema.Literal("setFunnel"),
    enabled: Schema.Boolean,
    port: GeminiPort,
  }),
  Schema.Struct({ ...geminiTarget, action: Schema.Literal("setWorkspaceMode"), mode: GeminiMode }),
  Schema.Struct({
    ...geminiTarget,
    action: Schema.Literals(["addFolder", "removeFolder"]),
    path: Schema.NonEmptyString,
  }),
  Schema.Struct({ ...geminiTarget, action: Schema.Literal("pair"), level: GeminiMcpAccessLevel }),
]);
export type GeminiMcpAccessCommand = typeof GeminiMcpAccessCommand.Type;
export const GeminiMcpAccessState = Schema.Struct({
  ...geminiTarget,
  listenerEnabled: Schema.Boolean,
  localPort: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 65535 })),
  funnelEnabled: Schema.Boolean,
  funnelPort: GeminiPort,
  autoCloseFunnel: Schema.Boolean,
  dnsName: Schema.NullOr(Schema.String),
  checks: GeminiMcpHealthChecks,
  workspaceMode: GeminiMode,
  folders: Schema.Array(Schema.String),
  pairing: Schema.optionalKey(
    Schema.Struct({ code: Schema.String, expiresAtMs: Schema.Int, level: GeminiMcpAccessLevel }),
  ),
  clients: Schema.Array(
    Schema.Struct({
      id: Schema.NonEmptyString,
      name: Schema.String,
      level: GeminiMcpAccessLevel,
      expiresAtMs: Schema.Int,
    }),
  ),
  logs: Schema.Array(GeminiMcpToolCallLogEntry).check(Schema.isMaxLength(10)),
});
export type GeminiMcpAccessState = typeof GeminiMcpAccessState.Type;
export const DesktopAccessCommand = Schema.Union([GeminiMcpAccessCommand, MobileAccessCommand]);
export const DesktopAccessState = Schema.Union([GeminiMcpAccessState, MobileAccessState]);
export type DesktopAccessCommand = typeof DesktopAccessCommand.Type;
export type DesktopAccessState = typeof DesktopAccessState.Type;
