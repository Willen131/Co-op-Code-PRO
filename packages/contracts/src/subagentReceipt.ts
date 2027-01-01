import * as Schema from "effect/Schema";

import { NonNegativeInt } from "./baseSchemas.ts";

export const SubagentVerifiedReceipt = Schema.Struct({
  changedFileCount: NonNegativeInt,
  insertions: NonNegativeInt,
  deletions: NonNegativeInt,
  scopeStatus: Schema.Literals(["clean", "violation", "unchecked"]),
  outOfScopeFiles: Schema.Array(Schema.String),
  verifyStatus: Schema.Literals(["passed", "failed", "skipped"]),
  verifyExitCode: Schema.optional(Schema.Int),
  verifyDurationMs: Schema.optional(NonNegativeInt),
  foldedSavedChars: NonNegativeInt,
  foldedEstimatedTokensSaved: NonNegativeInt,
  exportedSymbolSummary: Schema.optional(Schema.String),
  receiptText: Schema.String,
});
export type SubagentVerifiedReceipt = typeof SubagentVerifiedReceipt.Type;
