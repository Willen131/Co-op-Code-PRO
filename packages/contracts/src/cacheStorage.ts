import * as Schema from "effect/Schema";

export const CacheStorageId = Schema.Literals([
  "modelPrices",
  "pullRequests",
  "registryIndex",
  "appIcons",
  "cargoTargets",
  "scratchSessions",
]);
export type CacheStorageId = typeof CacheStorageId.Type;

export const CacheStorageItem = Schema.Struct({
  id: CacheStorageId,
  directory: Schema.String,
  bytes: Schema.NullOr(Schema.Number),
  directoryAvailable: Schema.optionalKey(Schema.Boolean),
});
export type CacheStorageItem = typeof CacheStorageItem.Type;

export class CacheStorageError extends Schema.TaggedError<CacheStorageError>()(
  "CacheStorageError",
  {},
) {
  override get message() {
    return "Could not clear the selected cache.";
  }
}
