import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { IsoDateTime, TrimmedNonEmptyString } from "./baseSchemas.ts";
import { ServerProviderUsageWindow } from "./providerUsageLimits.ts";

export const UsageApiProviderIds = [
  "openai",
  "anthropic",
  "deepseek",
  "openrouter",
  "kimi-cn",
  "kimi-global",
  "minimax-cn",
  "minimax-global",
  "xai",
  "vercel-ai-gateway",
  "aimlapi",
  "novita",
] as const;
/** @public */
export const UsagePlanProviderIds = [
  "minimax-plan-cn",
  "minimax-plan-global",
  "opencode-go",
  "glm-plan-cn",
  "glm-plan-global",
] as const;
/** @public */
export const RuntimeQuotaProviderIds = ["codex", "claude", "antigravity"] as const;
export const SubscriptionQuotaProviderIds = [
  ...RuntimeQuotaProviderIds,
  ...UsagePlanProviderIds,
] as const;
export const UsageCredentialProviderIds = [
  ...UsageApiProviderIds,
  ...UsagePlanProviderIds,
] as const;
export const UsageApiProviderId = Schema.Literals(UsageApiProviderIds);
export type UsageApiProviderId = typeof UsageApiProviderId.Type;
export const UsagePlanProviderId = Schema.Literals(UsagePlanProviderIds);
export type UsagePlanProviderId = typeof UsagePlanProviderId.Type;
export type RuntimeQuotaProviderId = (typeof RuntimeQuotaProviderIds)[number];
export const SubscriptionQuotaProviderId = Schema.Literals(SubscriptionQuotaProviderIds);
export type SubscriptionQuotaProviderId = typeof SubscriptionQuotaProviderId.Type;
export const UsageCredentialProviderId = Schema.Literals(UsageCredentialProviderIds);
export type UsageCredentialProviderId = typeof UsageCredentialProviderId.Type;

export const isUsagePlanProvider = Schema.is(UsagePlanProviderId);

export const UsageMonitorTier = Schema.Literals(["api", "subscription"]);
export type UsageMonitorTier = typeof UsageMonitorTier.Type;
export const UsageRefreshFrequency = Schema.Literals(["manual", "15m", "30m"]);
export type UsageRefreshFrequency = typeof UsageRefreshFrequency.Type;
export const SubscriptionQuotaSource = Schema.Literals(["local", "cli", "api"]);
export type SubscriptionQuotaSource = typeof SubscriptionQuotaSource.Type;
export const UsageTeamId = Schema.String.check(Schema.isPattern(/^[a-zA-Z0-9_-]{1,80}$/u));

const Off = Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(false)));
const ConsentAt = Schema.NullOr(IsoDateTime).pipe(Schema.withDecodingDefault(Effect.succeed(null)));
function withDefaults<S extends Schema.Top & { readonly DecodingServices: never }>(
  schema: S,
  defaults: S["Encoded"],
) {
  return schema.pipe(
    Schema.withDecodingDefault(Effect.succeed(Schema.decodeSync(schema)(defaults))),
  );
}

const quotaProvider = (source: SubscriptionQuotaSource) =>
  withDefaults(
    Schema.Struct({
      added: Off,
      enabled: Off,
      consentAt: ConsentAt,
      source: SubscriptionQuotaSource.pipe(Schema.withDecodingDefault(Effect.succeed(source))),
    }),
    {},
  );

export const SubscriptionQuotaSettings = Schema.Struct({
  enabled: Off,
  consentAt: ConsentAt,
  refresh: UsageRefreshFrequency.pipe(
    Schema.withDecodingDefault(Effect.succeed("manual" as const)),
  ),
  codex: quotaProvider("cli"),
  claude: quotaProvider("local"),
  antigravity: quotaProvider("local"),
  "minimax-plan-cn": quotaProvider("api"),
  "minimax-plan-global": quotaProvider("api"),
  "opencode-go": quotaProvider("api"),
  "glm-plan-cn": quotaProvider("api"),
  "glm-plan-global": quotaProvider("api"),
});
export type SubscriptionQuotaSettings = typeof SubscriptionQuotaSettings.Type;

const UsageApiSettings = withDefaults(
  Schema.Struct({
    openai: Off,
    anthropic: Off,
    deepseek: Off,
    openrouter: Off,
    "kimi-cn": Off,
    "kimi-global": Off,
    "minimax-cn": Off,
    "minimax-global": Off,
    xai: Off,
    "vercel-ai-gateway": Off,
    aimlapi: Off,
    novita: Off,
  }),
  {},
);

export function normalizeUsageDashboardUrl(value: string): string | null {
  if (value.length > 2048 || !/^https:\/\//iu.test(value.trim())) return null;
  try {
    const url = new URL(value.trim());
    if (url.protocol !== "https:" || url.username || url.password) return null;
    const hash = url.hash.slice(1);
    const fragmentParameters = new URLSearchParams(hash.slice(hash.indexOf("?") + 1));
    for (const name of [...url.searchParams.keys(), ...fragmentParameters.keys()]) {
      if (
        /^(?:access[_-]token|api[_-]?key|auth[_-]token|id[_-]token|password|refresh[_-]token|secret|token)$/iu.test(
          name,
        )
      )
        return null;
    }
    return url.href;
  } catch {
    return null;
  }
}

export const UsageDashboardId = Schema.String.check(
  Schema.isPattern(/^dashboard-[a-z0-9-]{1,64}$/u),
);
export const UsageDashboard = Schema.Struct({
  tier: UsageMonitorTier,
  label: TrimmedNonEmptyString.check(Schema.isMaxLength(80)),
  url: Schema.String.check(
    Schema.makeFilter((value) => normalizeUsageDashboardUrl(value) === value),
  ),
});
export type UsageDashboard = typeof UsageDashboard.Type;

export const UsageMonitorSettings = Schema.Struct({
  api: UsageApiSettings,
  apiAdded: UsageApiSettings,
  xaiTeamId: Schema.NullOr(UsageTeamId).pipe(Schema.withDecodingDefault(Effect.succeed(null))),
  subscription: withDefaults(SubscriptionQuotaSettings, {}),
  dashboards: withDefaults(Schema.Record(UsageDashboardId, UsageDashboard), {}),
});
export type UsageMonitorSettings = typeof UsageMonitorSettings.Type;
export const DEFAULT_USAGE_MONITOR_SETTINGS = Schema.decodeSync(UsageMonitorSettings)({});

const quotaProviderPatch = Schema.Struct({
  added: Schema.optionalKey(Schema.Boolean),
  enabled: Schema.optionalKey(Schema.Boolean),
  consentAt: Schema.optionalKey(Schema.NullOr(IsoDateTime)),
  source: Schema.optionalKey(SubscriptionQuotaSource),
});
const apiFlagsPatch = Schema.Struct({
  openai: Schema.optionalKey(Schema.Boolean),
  anthropic: Schema.optionalKey(Schema.Boolean),
  deepseek: Schema.optionalKey(Schema.Boolean),
  openrouter: Schema.optionalKey(Schema.Boolean),
  "kimi-cn": Schema.optionalKey(Schema.Boolean),
  "kimi-global": Schema.optionalKey(Schema.Boolean),
  "minimax-cn": Schema.optionalKey(Schema.Boolean),
  "minimax-global": Schema.optionalKey(Schema.Boolean),
  xai: Schema.optionalKey(Schema.Boolean),
  "vercel-ai-gateway": Schema.optionalKey(Schema.Boolean),
  aimlapi: Schema.optionalKey(Schema.Boolean),
  novita: Schema.optionalKey(Schema.Boolean),
});

export const UsageMonitorSettingsPatch = Schema.Struct({
  api: Schema.optionalKey(apiFlagsPatch),
  apiAdded: Schema.optionalKey(apiFlagsPatch),
  xaiTeamId: Schema.optionalKey(Schema.NullOr(UsageTeamId)),
  subscription: Schema.optionalKey(
    Schema.Struct({
      enabled: Schema.optionalKey(Schema.Boolean),
      consentAt: Schema.optionalKey(Schema.NullOr(IsoDateTime)),
      refresh: Schema.optionalKey(UsageRefreshFrequency),
      codex: Schema.optionalKey(quotaProviderPatch),
      claude: Schema.optionalKey(quotaProviderPatch),
      antigravity: Schema.optionalKey(quotaProviderPatch),
      "minimax-plan-cn": Schema.optionalKey(quotaProviderPatch),
      "minimax-plan-global": Schema.optionalKey(quotaProviderPatch),
      "opencode-go": Schema.optionalKey(quotaProviderPatch),
      "glm-plan-cn": Schema.optionalKey(quotaProviderPatch),
      "glm-plan-global": Schema.optionalKey(quotaProviderPatch),
    }),
  ),
  dashboards: Schema.optionalKey(Schema.Record(UsageDashboardId, Schema.NullOr(UsageDashboard))),
});
export type UsageMonitorSettingsPatch = typeof UsageMonitorSettingsPatch.Type;

export function usageApiProviderAdded(
  config: UsageMonitorSettings,
  id: UsageApiProviderId,
): boolean {
  return config.apiAdded[id] || config.api[id];
}
export function subscriptionQuotaProviderAdded(
  config: SubscriptionQuotaSettings,
  id: SubscriptionQuotaProviderId,
): boolean {
  return config[id].added || config[id].enabled;
}
export function subscriptionQuotaEnabled(
  config: SubscriptionQuotaSettings,
  id: SubscriptionQuotaProviderId,
): boolean {
  return (
    config.enabled &&
    config.consentAt !== null &&
    config[id].enabled &&
    config[id].consentAt !== null
  );
}

export const UsageSnapshotStatus = Schema.Literals([
  "disabled",
  "ready",
  "ok",
  "missingKey",
  "missingTeam",
  "invalidCredentials",
  "rateLimited",
  "unavailable",
  "invalidResponse",
  "unsupported",
  "noLocalData",
  "noLimits",
]);
export type UsageSnapshotStatus = typeof UsageSnapshotStatus.Type;
export const UsageDataSource = Schema.Literals(["local", "api", "cli", "oauth", "web"]);
export type UsageDataSource = typeof UsageDataSource.Type;

const UsageMoney = Schema.Struct({
  currency: Schema.String.check(Schema.isPattern(/^[A-Z]{3}$/u)),
  amount: Schema.Number.check(Schema.isFinite()),
  kind: Schema.Literals(["balance", "spend7d"]),
});
const UsageAmount = Schema.Union([
  UsageMoney,
  Schema.Struct({ kind: Schema.Literal("credits"), amount: Schema.Finite }),
]);
export const UsageSnapshot = Schema.Struct({
  provider: Schema.Literals([...UsageApiProviderIds, ...SubscriptionQuotaProviderIds]),
  tier: UsageMonitorTier,
  source: UsageDataSource,
  status: UsageSnapshotStatus,
  checkedAt: Schema.NullOr(IsoDateTime),
  amounts: Schema.Array(UsageAmount),
  accounts: Schema.Array(
    Schema.Struct({
      id: TrimmedNonEmptyString,
      label: TrimmedNonEmptyString,
      checkedAt: IsoDateTime,
      windows: Schema.Array(ServerProviderUsageWindow),
      status: Schema.Literals(["ok", "unavailable", "noLocalData"]),
    }),
  ),
});
export type UsageSnapshot = typeof UsageSnapshot.Type;

export const UsageMonitorRefreshInput = Schema.Struct({ tier: UsageMonitorTier });
export const UsageMonitorCredentialInput = Schema.Struct({
  provider: UsageCredentialProviderId,
  key: Schema.NullOr(Schema.RedactedFromValue(Schema.String)),
});
export type UsageMonitorCredentialInput = typeof UsageMonitorCredentialInput.Type;

export class UsageMonitorError extends Schema.TaggedError<UsageMonitorError>()(
  "UsageMonitorError",
  { operation: Schema.Literals(["read", "refresh", "credential", "clear"]) },
) {
  override get message(): string {
    return "Usage monitor operation failed.";
  }
}
