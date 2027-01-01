import * as Schema from "effect/Schema";
import { NonNegativeInt, TrimmedNonEmptyString } from "./baseSchemas.ts";
import { ProviderInstanceId } from "./providerInstance.ts";

export class ProviderSkillsError extends Schema.TaggedError<ProviderSkillsError>()(
  "ProviderSkillsError",
  {
    message: Schema.String,
    reason: Schema.Literals([
      "invalid_path",
      "not_found",
      "access_denied",
      "too_large",
      "binary_file",
      "read_failed",
    ]),
  },
) {}

export const ProviderSkillsListInput = Schema.Struct({
  instanceId: ProviderInstanceId,
  cwd: Schema.optional(TrimmedNonEmptyString),
});
export type ProviderSkillsListInput = typeof ProviderSkillsListInput.Type;

export const ProviderManagedSkillRow = Schema.Struct({
  key: TrimmedNonEmptyString,
  name: TrimmedNonEmptyString,
  displayName: Schema.optional(TrimmedNonEmptyString),
  description: Schema.optional(Schema.String),
  shortDescription: Schema.optional(Schema.String),
  path: TrimmedNonEmptyString,
  scope: TrimmedNonEmptyString,
  enabled: Schema.Boolean,
  updatedAtMs: Schema.NullOr(Schema.Number),
  manageable: Schema.Boolean,
  canToggle: Schema.Boolean,
  canTrash: Schema.Boolean,
  canReveal: Schema.Boolean,
  usageCount: Schema.optional(NonNegativeInt),
  lastUsedAt: Schema.optional(Schema.NullOr(Schema.String)),
  disabledReason: Schema.optional(Schema.String),
});
export type ProviderManagedSkillRow = typeof ProviderManagedSkillRow.Type;

export const ProviderSkillsListResult = Schema.Struct({
  skills: Schema.Array(ProviderManagedSkillRow),
});
export type ProviderSkillsListResult = typeof ProviderSkillsListResult.Type;

export const ProviderSkillsDetailInput = Schema.Struct({
  ...ProviderSkillsListInput.fields,
  skillPath: TrimmedNonEmptyString,
});
export type ProviderSkillsDetailInput = typeof ProviderSkillsDetailInput.Type;

export const ProviderSkillDetail = Schema.Struct({
  name: TrimmedNonEmptyString,
  displayName: Schema.optional(TrimmedNonEmptyString),
  agentId: TrimmedNonEmptyString,
  description: Schema.String,
  enabled: Schema.Boolean,
  rawContent: Schema.String,
  bodyMarkdown: Schema.String,
  skillPath: TrimmedNonEmptyString,
  skillDirPath: TrimmedNonEmptyString,
  updatedAtMs: Schema.NullOr(Schema.Number),
  bundledFiles: Schema.Array(TrimmedNonEmptyString),
  scopeLabel: TrimmedNonEmptyString,
  manageable: Schema.Boolean,
});
export type ProviderSkillDetail = typeof ProviderSkillDetail.Type;

export const ProviderSkillsReadBundledFileInput = Schema.Struct({
  ...ProviderSkillsDetailInput.fields,
  relativePath: TrimmedNonEmptyString,
});
export type ProviderSkillsReadBundledFileInput = typeof ProviderSkillsReadBundledFileInput.Type;

export const ProviderSkillsReadBundledFileResult = Schema.Struct({
  relativePath: TrimmedNonEmptyString,
  content: Schema.String,
  truncated: Schema.Boolean,
  byteLength: NonNegativeInt,
});
export type ProviderSkillsReadBundledFileResult = typeof ProviderSkillsReadBundledFileResult.Type;
