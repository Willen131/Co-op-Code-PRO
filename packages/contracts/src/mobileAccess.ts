import * as Schema from "effect/Schema";
import { AuthSessionId } from "./baseSchemas.ts";

export const MOBILE_ACCESS_CONTROL_PATH = "/api/desktop/mobile-access";
export const MOBILE_ACCESS_SUBJECT = "mobile-access";

export const MOBILE_ACCESS_ORIGIN_PATTERN = /^https:\/\/[a-z0-9-]+\.[a-z0-9-]+\.ts\.net$/u;

export const MOBILE_FILES_PATH = "/api/mobile/files";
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
export const MobileAccessCommand = Schema.Union([
  Schema.Struct({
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
  Schema.Struct({ action: Schema.Literal("project"), path: Schema.NullOr(Schema.String) }),
  Schema.Struct({ action: Schema.Literal("fileMode"), mode: MobileFileMode }),
  Schema.Struct({
    action: Schema.Literals(["addFolder", "removeFolder"]),
    path: Schema.NonEmptyString,
  }),
  Schema.Struct({ action: Schema.Literal("autoClose"), enabled: Schema.Boolean }),
  Schema.Struct({ action: Schema.Literal("revoke"), sessionId: AuthSessionId }),
]);
export type MobileAccessCommand = typeof MobileAccessCommand.Type;

export const MobileAccessState = Schema.Struct({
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
