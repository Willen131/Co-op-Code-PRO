import {
  AuthProvidersManageScope,
  SubscriptionQuotaProviderIds,
  UsageApiProviderIds,
  UsageTeamId,
  isUsagePlanProvider,
  subscriptionQuotaEnabled,
  subscriptionQuotaProviderAdded,
  usageApiProviderAdded,
  type EnvironmentId,
  type SubscriptionQuotaProviderId,
  type UsageApiProviderId,
  type UsageCredentialProviderId,
  type UsageMonitorSettings,
  type UsageMonitorSettingsPatch,
  type UsageMonitorTier,
} from "@coop-code/contracts";
import * as Redacted from "effect/Redacted";
import * as Schema from "effect/Schema";
import { msg, useGT, useMessages } from "gt-react";
import { useState } from "react";

import { ensureLocalApi } from "../../localApi";
import { serverEnvironment } from "../../state/server";
import { useEnvironmentScope } from "../../state/session";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import { toastManager } from "../ui/toast";
import { UsageDashboardButton } from "../usage/UsageDashboardButton";
import { USAGE_PROVIDER_NAMES } from "../usage/usageMonitorCopy";
import { useSettingsScope } from "./SettingsScopeContext";
import { UsageProviderPicker } from "./UsageProviderPicker";
import { SettingsPageContainer, SettingsRow, SettingsSection } from "./settingsLayout";

const API_KEY_HELP = {
  deepseek: msg("DeepSeek API key for reading the account balance."),
  openrouter: msg("OpenRouter management key for reading remaining credits."),
  openai: msg("OpenAI organization Admin API key for reading the last seven days of billed costs."),
  anthropic: msg("Anthropic Admin API key with cost analytics access."),
  "kimi-cn": msg("Kimi API key for the selected region."),
  "kimi-global": msg("Kimi API key for the selected region."),
  "minimax-cn": msg("MiniMax pay-as-you-go API key for the selected region."),
  "minimax-global": msg("MiniMax pay-as-you-go API key for the selected region."),
  xai: msg("xAI management API key with billing access."),
  "vercel-ai-gateway": msg("Use your team's Vercel AI Gateway API key."),
  aimlapi: msg("Use your AI/ML API key."),
  novita: msg("Use a Novita AI API key with balance access."),
  "minimax-plan-cn": msg("MiniMax Token Plan key for the selected region."),
  "minimax-plan-global": msg("MiniMax Token Plan key for the selected region."),
  "opencode-go": msg("Use your OpenCode Go plan API key."),
  "glm-plan-cn": msg("Use your GLM Coding Plan API key for the selected region."),
  "glm-plan-global": msg("Use your GLM Coding Plan API key for the selected region."),
} satisfies Record<UsageCredentialProviderId, string>;

const SUBSCRIPTION_QUOTA_WARNING = msg(
  "Review the provider’s terms before enabling automatic checks. If the provider does not allow third-party quota queries, requests may be limited or blocked, and your account could be suspended or banned.",
);

function UsageKeyRow({
  provider,
  disabled,
  onSave,
}: {
  provider: UsageCredentialProviderId;
  disabled: boolean;
  onSave: (provider: UsageCredentialProviderId, key: string | null) => Promise<boolean>;
}) {
  const gt = useGT();
  const m = useMessages();
  const [key, setKey] = useState("");
  const label = m(USAGE_PROVIDER_NAMES[provider]);
  const writeKey = async (value: string | null) => {
    if (await onSave(provider, value)) setKey("");
  };
  const candidate = key.trim();
  return (
    <SettingsRow
      title={gt("{provider} API key", { provider: label })}
      description={m(API_KEY_HELP[provider])}
      control={
        <div className="flex max-w-full flex-wrap items-center justify-end gap-2">
          <Input
            aria-label={gt("{provider} API key", { provider: label })}
            type="password"
            autoComplete="off"
            spellCheck={false}
            placeholder={gt("Enter or replace key")}
            value={key}
            maxLength={1024}
            disabled={disabled}
            onChange={(event) => setKey(event.currentTarget.value)}
          />
          <Button
            size="sm-pill"
            variant="outline"
            disabled={disabled || !/^[\x21-\x7e]+$/u.test(candidate)}
            onClick={() => void writeKey(candidate)}
          >
            {gt("Save")}
          </Button>
          <Button
            size="sm-pill"
            variant="ghost"
            disabled={disabled}
            onClick={() => void writeKey(null)}
          >
            {gt("Remove key")}
          </Button>
        </div>
      }
    />
  );
}

const isTeamId = Schema.is(UsageTeamId);

function XaiTeamRow({
  savedId,
  disabled,
  onSave,
}: {
  savedId: string | null;
  disabled: boolean;
  onSave: (value: string | null) => void;
}) {
  const gt = useGT();
  const [teamId, setTeamId] = useState(savedId ?? "");
  const candidate = teamId.trim();
  return (
    <SettingsRow
      title={gt("xAI team ID")}
      description={gt(
        "Use the team ID from the xAI console. Letters, numbers, hyphens and underscores are accepted.",
      )}
      control={
        <div className="flex items-center gap-2">
          <Input
            aria-label={gt("xAI team ID")}
            value={teamId}
            maxLength={80}
            disabled={disabled}
            spellCheck={false}
            onChange={(event) => setTeamId(event.currentTarget.value)}
          />
          <Button
            size="sm-pill"
            variant="outline"
            disabled={
              disabled ||
              (candidate !== "" && !isTeamId(candidate)) ||
              candidate === (savedId ?? "")
            }
            onClick={() => onSave(candidate || null)}
          >
            {gt("Save")}
          </Button>
        </div>
      }
    />
  );
}

function MonitorSettings({
  environmentId,
  config,
}: {
  environmentId: EnvironmentId;
  config: UsageMonitorSettings;
}) {
  const gt = useGT();
  const m = useMessages();
  const canManage = useEnvironmentScope(environmentId, AuthProvidersManageScope);
  const [pending, setPending] = useState(false);
  const [adding, setAdding] = useState<UsageMonitorTier | null>(null);
  const save = useAtomCommand(serverEnvironment.updateSettings, { reportFailure: false });
  const clear = useAtomCommand(serverEnvironment.clearUsageMonitor, { reportFailure: false });
  const saveKey = useAtomCommand(serverEnvironment.setUsageMonitorCredential, {
    reportFailure: false,
    reportDefect: false,
  });
  const subscription = config.subscription;
  const disabled = pending || !canManage;
  const active = subscription.enabled && subscription.consentAt !== null;
  const apiProviders = UsageApiProviderIds.filter((provider) =>
    usageApiProviderAdded(config, provider),
  );
  const quotaProviders = SubscriptionQuotaProviderIds.filter((provider) =>
    subscriptionQuotaProviderAdded(subscription, provider),
  );
  const dashboardEntries = Object.entries(config.dashboards);
  const apiDashboards = dashboardEntries.filter(([, dashboard]) => dashboard.tier === "api");
  const quotaDashboards = dashboardEntries.filter(
    ([, dashboard]) => dashboard.tier === "subscription",
  );

  const writeKey = async (provider: UsageCredentialProviderId, value: string | null) => {
    const result = await saveKey({
      environmentId,
      input: { provider, key: value === null ? null : Redacted.make(value) },
    });
    if (result._tag === "Success") return true;
    toastManager.add({ type: "error", title: gt("Could not save the API key.") });
    return false;
  };
  const withPending = <T,>(work: () => Promise<T>) => {
    setPending(true);
    return work().finally(() => setPending(false));
  };
  const updateKey = async (provider: UsageCredentialProviderId, value: string | null) => {
    if (disabled) return false;
    return withPending(async () => {
      if (!(await writeKey(provider, value))) return false;
      toastManager.add({
        type: "success",
        title: value === null ? gt("API key removed.") : gt("API key saved."),
      });
      return true;
    });
  };
  const apply = async (
    update: () => UsageMonitorSettingsPatch,
    confirm?: string,
    removeCredential?: UsageCredentialProviderId,
  ) => {
    if (disabled) return false;
    return withPending(async () => {
      if (confirm && !(await ensureLocalApi().dialogs.confirm(confirm))) return false;
      if (removeCredential && !(await writeKey(removeCredential, null))) return false;
      const result = await save({ environmentId, input: { patch: { usageMonitoring: update() } } });
      if (result._tag === "Success") return true;
      toastManager.add({ type: "error", title: gt("Could not save usage monitoring settings.") });
      return false;
    });
  };
  const setGlobalEnabled = (enabled: boolean) =>
    apply(
      () => ({
        subscription: {
          enabled,
          consentAt: enabled ? new Date().toISOString() : null,
        },
      }),
      enabled
        ? [gt("Enable subscription monitoring?"), m(SUBSCRIPTION_QUOTA_WARNING)].join("\n\n")
        : undefined,
    );
  const setProviderEnabled = (provider: SubscriptionQuotaProviderId, enabled: boolean) =>
    apply(
      () => ({
        subscription: {
          [provider]: {
            added: true,
            enabled,
            consentAt: enabled ? new Date().toISOString() : null,
          },
        },
      }),
      enabled
        ? [
            gt("Enable subscription monitoring for {provider}?", {
              provider: m(USAGE_PROVIDER_NAMES[provider]),
            }),
            m(SUBSCRIPTION_QUOTA_WARNING),
          ].join("\n\n")
        : undefined,
    );
  const removeProvider = (
    provider: UsageApiProviderId | SubscriptionQuotaProviderId,
    patch: UsageMonitorSettingsPatch,
    credential?: UsageCredentialProviderId,
  ) =>
    apply(
      () => patch,
      credential
        ? gt("Remove {provider} and its saved API key?", {
            provider: m(USAGE_PROVIDER_NAMES[provider]),
          })
        : undefined,
      credential,
    );
  const clearData = async () => {
    return withPending(async () => {
      const confirmed = await ensureLocalApi().dialogs.confirm(
        gt(
          "Remove usage monitoring API keys and cached results, and turn off all account queries?",
        ),
        { variant: "destructive" },
      );
      if (!confirmed) return;
      const result = await clear({ environmentId, input: {} });
      toastManager.add({
        type: result._tag === "Success" ? "success" : "error",
        title:
          result._tag === "Success"
            ? gt("Usage monitor data cleared.")
            : gt("Could not clear usage monitor data."),
      });
    });
  };
  const addButton = (tier: UsageMonitorTier) => (
    <Button size="sm-pill" variant="outline" disabled={disabled} onClick={() => setAdding(tier)}>
      {gt("Add usage provider")}
    </Button>
  );
  const emptyProviders = (
    <SettingsRow
      title={gt("No providers added")}
      description={gt("Add a provider to monitor its account or open its usage dashboard.")}
    />
  );
  const renderDashboards = (entries: typeof dashboardEntries) =>
    entries.map(([id, dashboard]) => (
      <SettingsRow
        key={id}
        title={dashboard.label}
        description={gt("Dashboard link · {host}", { host: new URL(dashboard.url).hostname })}
        control={
          <div className="flex flex-wrap justify-end gap-2">
            <UsageDashboardButton url={dashboard.url} />
            <Button
              size="sm-pill"
              variant="ghost"
              disabled={disabled}
              onClick={() => void apply(() => ({ dashboards: { [id]: null } }))}
            >
              {gt("Remove")}
            </Button>
          </div>
        }
      />
    ));

  return (
    <>
      <SettingsSection title={gt("API usage")} id="usage-api" headerAction={addButton("api")}>
        {apiProviders.length === 0 && apiDashboards.length === 0 && emptyProviders}
        {apiProviders.map((provider) => (
          <div key={provider}>
            <SettingsRow
              title={m(USAGE_PROVIDER_NAMES[provider])}
              control={
                <div className="flex items-center gap-2">
                  <Switch
                    checked={config.api[provider]}
                    disabled={disabled}
                    aria-label={gt("Enable API usage for {provider}", {
                      provider: m(USAGE_PROVIDER_NAMES[provider]),
                    })}
                    onCheckedChange={(enabled) =>
                      void apply(() => ({
                        api: { [provider]: enabled },
                        apiAdded: { [provider]: true },
                      }))
                    }
                  />
                  <Button
                    size="sm-pill"
                    variant="ghost"
                    disabled={disabled}
                    onClick={() =>
                      void removeProvider(
                        provider,
                        {
                          api: { [provider]: false },
                          apiAdded: { [provider]: false },
                          ...(provider === "xai" ? { xaiTeamId: null } : {}),
                        },
                        provider,
                      )
                    }
                  >
                    {gt("Remove")}
                  </Button>
                </div>
              }
            />
            <div className="mx-3 mb-3 divide-y divide-hairline rounded-xl bg-subcard sm:mx-4">
              <UsageKeyRow provider={provider} disabled={disabled} onSave={updateKey} />
              {provider === "xai" && (
                <XaiTeamRow
                  key={config.xaiTeamId}
                  savedId={config.xaiTeamId}
                  disabled={disabled}
                  onSave={(xaiTeamId) => void apply(() => ({ xaiTeamId }))}
                />
              )}
            </div>
          </div>
        ))}
        {renderDashboards(apiDashboards)}
      </SettingsSection>
      <SettingsSection
        title={gt("Subscription limits")}
        id="subscription-quota"
        headerAction={addButton("subscription")}
      >
        {quotaProviders.length === 0 && quotaDashboards.length === 0 && emptyProviders}
        {quotaProviders.length > 0 && (
          <>
            <SettingsRow
              title={gt("Subscription quota queries")}
              description={gt(
                "Off by default. Enable each provider and choose a source to see remaining limits.",
              )}
              control={
                <Switch
                  checked={active}
                  disabled={disabled}
                  aria-label={gt("Subscription quota queries")}
                  onCheckedChange={(enabled) => void setGlobalEnabled(enabled)}
                />
              }
            />
            {quotaProviders.map((provider) => (
              <div key={provider}>
                <SettingsRow
                  title={m(USAGE_PROVIDER_NAMES[provider])}
                  description={
                    provider === "claude"
                      ? gt("Uses limit events from regular Claude Code conversations.")
                      : provider === "antigravity"
                        ? gt("Uses limits already reported by the runtime, when available.")
                        : provider === "codex"
                          ? gt(
                              "The official Codex CLI uses your subscription credentials to read limits. Local data uses previously reported limits.",
                            )
                          : undefined
                  }
                  control={
                    <div className="flex flex-wrap items-center justify-end gap-2">
                      {provider === "codex" ? (
                        <Select
                          value={subscription.codex.source}
                          disabled={disabled}
                          onValueChange={(source) => {
                            if (source !== "cli" && source !== "local") return;
                            void apply(() => ({
                              subscription: {
                                codex: { added: true, source, enabled: false, consentAt: null },
                              },
                            }));
                          }}
                        >
                          <SelectTrigger aria-label={gt("Codex quota source")}>
                            <SelectValue />
                          </SelectTrigger>
                          <SelectContent>
                            <SelectItem value="local">{gt("Local data · low risk")}</SelectItem>
                            <SelectItem value="cli">{gt("Official CLI · higher risk")}</SelectItem>
                          </SelectContent>
                        </Select>
                      ) : (
                        <span className="rounded-full border border-accent-border bg-accent-soft px-2.5 py-0.5 text-xs font-medium text-accent-soft-fg">
                          {isUsagePlanProvider(provider)
                            ? gt("Official API")
                            : gt("Local data · low risk")}
                        </span>
                      )}
                      <Switch
                        aria-label={gt("Enable subscription limits for {provider}", {
                          provider: m(USAGE_PROVIDER_NAMES[provider]),
                        })}
                        checked={subscriptionQuotaEnabled(subscription, provider)}
                        disabled={disabled || !active}
                        onCheckedChange={(enabled) => void setProviderEnabled(provider, enabled)}
                      />
                      <Button
                        size="sm-pill"
                        variant="ghost"
                        disabled={disabled}
                        onClick={() =>
                          void removeProvider(
                            provider,
                            {
                              subscription: {
                                [provider]: { added: false, enabled: false, consentAt: null },
                              },
                            },
                            isUsagePlanProvider(provider) ? provider : undefined,
                          )
                        }
                      >
                        {gt("Remove")}
                      </Button>
                    </div>
                  }
                />
                {isUsagePlanProvider(provider) && (
                  <div className="mx-3 mb-3 rounded-xl bg-subcard sm:mx-4">
                    <UsageKeyRow provider={provider} disabled={disabled} onSave={updateKey} />
                  </div>
                )}
              </div>
            ))}
            <SettingsRow
              title={gt("Quota refresh frequency")}
              description={gt(
                "Scheduled refresh runs while this environment is online. Failed sources are reported without trying another source.",
              )}
              control={
                <Select
                  value={subscription.refresh}
                  disabled={disabled || !active}
                  onValueChange={(refresh) => {
                    if (refresh === "manual" || refresh === "15m" || refresh === "30m") {
                      void apply(() => ({ subscription: { refresh } }));
                    }
                  }}
                >
                  <SelectTrigger aria-label={gt("Quota refresh frequency")}>
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="manual">{gt("Manual")}</SelectItem>
                    <SelectItem value="15m">{gt("Every 15 minutes")}</SelectItem>
                    <SelectItem value="30m">{gt("Every 30 minutes")}</SelectItem>
                  </SelectContent>
                </Select>
              }
            />
          </>
        )}
        {renderDashboards(quotaDashboards)}
        <SettingsRow
          title={gt("Usage monitoring data")}
          description={gt("Clears keys saved on this page and cached balances and limits.")}
          control={
            <Button
              size="sm-pill"
              variant="outline"
              disabled={disabled}
              onClick={() => void clearData()}
            >
              {gt("Clear credentials and cache")}
            </Button>
          }
        />
      </SettingsSection>
      {adding !== null && (
        <UsageProviderPicker
          tier={adding}
          config={config}
          pending={disabled}
          onAdd={(patch) => apply(() => patch)}
          onClose={() => setAdding(null)}
        />
      )}
    </>
  );
}

export function UsageMonitorSettingsPage() {
  const gt = useGT();
  const { connectedEnvironments } = useSettingsScope();
  const environment = connectedEnvironments[0];
  const config = environment?.serverConfig?.settings.usageMonitoring;
  return (
    <SettingsPageContainer>
      {environment && config ? (
        <MonitorSettings
          key={environment.environmentId}
          environmentId={environment.environmentId}
          config={config}
        />
      ) : (
        <p className="rounded-xl bg-subcard px-4 py-3 text-sm text-muted-foreground">
          {gt("Connect an environment to configure usage monitoring.")}
        </p>
      )}
    </SettingsPageContainer>
  );
}
