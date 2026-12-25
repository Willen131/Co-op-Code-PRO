import {
  SubscriptionQuotaProviderIds,
  UsageApiProviderIds,
  normalizeUsageDashboardUrl,
  subscriptionQuotaProviderAdded,
  usageApiProviderAdded,
  type UsageDashboard,
  type UsageMonitorSettings,
  type UsageMonitorSettingsPatch,
  type UsageMonitorTier,
} from "@coop-code/contracts";
import { msg, useGT, useMessages } from "gt-react";
import { useId, useState, type FormEvent } from "react";
import { randomUUID } from "../../lib/utils";
import { Button } from "../ui/button";
import {
  Combobox,
  ComboboxCollection,
  ComboboxEmpty,
  ComboboxGroup,
  ComboboxGroupLabel,
  ComboboxInput,
  ComboboxItem,
  ComboboxList,
  ComboboxPopup,
} from "../ui/combobox";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Input } from "../ui/input";
import { USAGE_PROVIDER_NAMES } from "../usage/usageMonitorCopy";

const DASHBOARDS = {
  api: [
    ["gemini", "Google Gemini API", "https://aistudio.google.com/app/usage"],
    ["vertex", "Google Cloud Vertex AI", "https://console.cloud.google.com/billing"],
    ["bedrock", "Amazon Bedrock", "https://console.aws.amazon.com/costmanagement/"],
    ["alibaba", "Alibaba Cloud Model Studio (Qwen)", "https://bailian.console.aliyun.com/"],
    ["mistral", "Mistral AI", "https://console.mistral.ai/"],
    ["siliconflow", "SiliconFlow", "https://cloud.siliconflow.cn/"],
    ["zhipu", msg("Zhipu GLM API"), "https://open.bigmodel.cn/"],
    ["zai", "Z.ai GLM API", "https://z.ai/manage-apikey/billing"],
    ["groq", "Groq", "https://console.groq.com/"],
    ["foundry", "Microsoft Foundry", "https://ai.azure.com/"],
    ["volcengine", "Volcengine Ark (火山引擎方舟)", "https://console.volcengine.com/ark/"],
    ["baidu", "Baidu Qianfan (百度千帆)", "https://console.bce.baidu.com/qianfan/overview"],
    ["huggingface", "Hugging Face Inference Providers", "https://huggingface.co/settings/billing"],
    ["github-models", "GitHub Models", "https://github.com/settings/billing/usage"],
    ["opencode-console", "OpenCode Console", "https://opencode.ai/console"],
  ],
  subscription: [
    ["chatgpt", "ChatGPT", "https://chatgpt.com/#settings/Usage"],
    ["cursor", "Cursor", "https://cursor.com/dashboard"],
    ["copilot", "GitHub Copilot", "https://github.com/settings/billing/usage"],
    ["qwen", "Qwen Coding Plan", "https://bailian.console.aliyun.com/"],
    ["glm", "GLM Coding Plan", "https://open.bigmodel.cn/"],
    ["claude-web", "Claude (Web)", "https://claude.ai/settings/usage"],
    ["kiro", "Kiro", "https://app.kiro.dev/"],
    ["kimi-code", "Kimi Code", "https://www.kimi.com/code"],
    ["devin", "Devin Desktop (Windsurf)", "https://app.devin.ai/settings/plans"],
    ["ark-coding", "Ark Coding Plan (火山方舟)", "https://console.volcengine.com/ark/"],
  ],
} as const;

type ProviderOption = { value: string; label: string };

export function UsageProviderPicker({
  tier,
  config,
  pending,
  onAdd,
  onClose,
}: {
  tier: UsageMonitorTier;
  config: UsageMonitorSettings;
  pending: boolean;
  onAdd: (patch: UsageMonitorSettingsPatch) => Promise<boolean>;
  onClose: () => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const id = useId();
  const [query, setQuery] = useState("");
  const [selectedOption, select] = useState<ProviderOption | null>(null);
  const selection = selectedOption?.value ?? null;
  const [name, setName] = useState("");
  const [address, setAddress] = useState("");
  const [error, setError] = useState<string | null>(null);
  const api =
    tier === "api"
      ? UsageApiProviderIds.filter((provider) => !usageApiProviderAdded(config, provider))
      : [];
  const subscriptions =
    tier === "subscription"
      ? SubscriptionQuotaProviderIds.filter(
          (provider) => !subscriptionQuotaProviderAdded(config.subscription, provider),
        )
      : [];
  const dashboards = DASHBOARDS[tier].flatMap(([key, label, url]) => {
    const id = `dashboard-${tier}-${key}`;
    return config.dashboards[id] ? [] : [{ id, label: m(label), url }];
  });
  const groups = [
    {
      id: "integrations",
      label: gt("In-app monitoring"),
      items: [...api, ...subscriptions].map((provider) => ({
        value: provider,
        label: m(USAGE_PROVIDER_NAMES[provider]),
      })),
    },
    {
      id: "dashboards",
      label: gt("Dashboard links"),
      items: [
        ...dashboards.map(({ id, label }) => ({ value: id, label })),
        { value: "custom", label: gt("Custom dashboard") },
      ],
    },
  ];

  async function add(event: FormEvent) {
    event.preventDefault();
    const apiProvider = api.find((provider) => provider === selection);
    const quotaProvider = subscriptions.find((provider) => provider === selection);
    const dashboard = dashboards.find((item) => item.id === selection);
    let patch: UsageMonitorSettingsPatch;
    if (apiProvider) {
      patch = { apiAdded: { [apiProvider]: true } };
    } else if (quotaProvider) {
      patch = { subscription: { [quotaProvider]: { added: true } } };
    } else if (dashboard) {
      patch = {
        dashboards: { [dashboard.id]: { tier, label: dashboard.label, url: dashboard.url } },
      };
    } else if (selection === "custom") {
      const url = normalizeUsageDashboardUrl(address);
      if (!url) {
        setError(gt("Enter an HTTPS dashboard URL without credentials."));
        return;
      }
      const label = name.trim();
      if (!label) {
        setError(gt("Enter a provider name."));
        return;
      }
      const entry: UsageDashboard = { tier, label, url };
      patch = { dashboards: { [`dashboard-custom-${randomUUID()}`]: entry } };
    } else {
      return;
    }
    if (await onAdd(patch)) onClose();
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !pending) onClose();
      }}
    >
      <DialogPopup>
        <form className="contents" onSubmit={(event) => void add(event)}>
          <DialogHeader>
            <DialogTitle>{gt("Add usage provider")}</DialogTitle>
            <DialogDescription>
              {tier === "api" ? gt("API usage") : gt("Subscription limits")}
            </DialogDescription>
          </DialogHeader>
          <DialogPanel>
            <div className="space-y-3">
              <Combobox
                items={groups}
                value={selectedOption}
                inputValue={query}
                disabled={pending}
                isItemEqualToValue={(option, selected) => option.value === selected.value}
                onInputValueChange={(input, details) => {
                  setQuery(input);
                  if (
                    details.reason === "input-change" &&
                    selectedOption &&
                    input !== selectedOption.label
                  ) {
                    select(null);
                    setError(null);
                  }
                }}
                onValueChange={(value) => {
                  select(value);
                  setError(null);
                }}
              >
                <ComboboxInput
                  aria-label={gt("Search or choose a provider")}
                  placeholder={gt("Search or choose a provider")}
                />
                <ComboboxPopup>
                  <ComboboxEmpty>{gt("No matching providers")}</ComboboxEmpty>
                  <ComboboxList>
                    {(group: (typeof groups)[number]) => (
                      <ComboboxGroup key={group.id} items={group.items}>
                        <ComboboxGroupLabel>{group.label}</ComboboxGroupLabel>
                        <ComboboxCollection>
                          {(option: ProviderOption) => (
                            <ComboboxItem key={option.value} value={option}>
                              {option.label}
                            </ComboboxItem>
                          )}
                        </ComboboxCollection>
                      </ComboboxGroup>
                    )}
                  </ComboboxList>
                </ComboboxPopup>
              </Combobox>
              {selection === "custom" && (
                <>
                  <div className="space-y-1">
                    <label htmlFor={id + "-name"} className="text-sm">
                      {gt("Provider name")}
                    </label>
                    <Input
                      id={id + "-name"}
                      value={name}
                      maxLength={80}
                      disabled={pending}
                      onChange={(event) => {
                        setName(event.currentTarget.value);
                        setError(null);
                      }}
                    />
                  </div>
                  <div className="space-y-1">
                    <label htmlFor={id + "-url"} className="text-sm">
                      {gt("Dashboard URL")}
                    </label>
                    <Input
                      id={id + "-url"}
                      value={address}
                      maxLength={2048}
                      disabled={pending}
                      onChange={(event) => {
                        setAddress(event.currentTarget.value);
                        setError(null);
                      }}
                    />
                  </div>
                </>
              )}
              {(selection === "custom" || selection?.startsWith("dashboard-")) && (
                <p className="text-sm text-muted-foreground">
                  {gt("Open this dashboard to check usage manually.")}
                </p>
              )}
              {error && (
                <p className="text-sm text-destructive" role="alert">
                  {error}
                </p>
              )}
            </div>
          </DialogPanel>
          <DialogFooter>
            <Button type="button" variant="outline" disabled={pending} onClick={onClose}>
              {gt("Cancel")}
            </Button>
            <Button type="submit" disabled={pending || selection === null}>
              {gt("Add usage provider")}
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}
