import { useAtomValue, RegistryContext } from "@effect/atom-react";
import { AsyncResult } from "effect/reactivity";
import { useContext, useState } from "react";
import { useGT } from "gt-react";
import {
  ProviderDriverKind,
  ProviderInstanceId,
  isManagedDriverAllowed,
  type EnvironmentId,
  type LocalAgentTool,
} from "@coop-code/contracts";
import {
  useEnvironmentSettings,
  usePersistEnvironmentProviderInstanceMutation,
} from "../../hooks/useSettings";
import { useAtomCommand } from "../../state/use-atom-command";
import { agentSessionScan } from "../../state/agentSessions";
import { serverEnvironment } from "../../state/server";
import { Button } from "../ui/button";
import { Spinner } from "../ui/spinner";
import { toastManager } from "../ui/toast";

const fields = (value: unknown): Record<string, unknown> =>
  value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
const NAMES = {
  "claude-cli": "Claude Code CLI",
  "gemini-cli": "Gemini CLI",
  "agy-cli": "Antigravity CLI",
  "antigravity-ide": "Antigravity IDE",
  "antigravity-desktop": "Antigravity Desktop",
  "claude-desktop": "Claude Desktop",
};

function acpArgs(tool: LocalAgentTool) {
  return tool.launchArgs ?? (tool.kind === "agy-cli" ? ["acp"] : ["--acp"]);
}
function matchesLocalCommand(config: unknown, tool: LocalAgentTool) {
  const { commandPath, commandArgs } = fields(config);
  const args = acpArgs(tool);
  return (
    !!tool.launchPath &&
    commandPath === tool.launchPath &&
    Array.isArray(commandArgs) &&
    commandArgs.length === args.length &&
    args.every((value, i) => value === commandArgs[i])
  );
}

export function DetectedLocalAgents({
  environmentId,
  readOnly,
}: {
  environmentId: EnvironmentId;
  readOnly: boolean;
}) {
  const gt = useGT();
  const query = agentSessionScan({ environmentId, input: { toolsOnly: true } });
  const result = useAtomValue(query);
  const registry = useContext(RegistryContext);
  const settings = useEnvironmentSettings(environmentId);
  const config = useAtomValue(serverEnvironment.configValueAtom(environmentId));
  const persist = usePersistEnvironmentProviderInstanceMutation(environmentId);
  const refreshProviders = useAtomCommand(serverEnvironment.refreshProviders, {
    reportFailure: false,
  });
  const [busy, setBusy] = useState(false);
  const tools = AsyncResult.getOrElse(result, () => null)?.localTools ?? [];
  function target(tool: LocalAgentTool) {
    const claude = tool.kind === "claude-cli";
    const match =
      !claude &&
      Object.entries(settings.providerInstances).find(
        ([, instance]) =>
          instance.driver === "acpRegistry" && matchesLocalCommand(instance.config, tool),
      );
    return {
      instanceId: ProviderInstanceId.make(claude ? "claudeAgent" : match ? match[0] : tool.kind),
      driver: ProviderDriverKind.make(claude ? "claudeAgent" : "acpRegistry"),
    };
  }
  async function add(tool: LocalAgentTool) {
    if (!tool.launchPath || busy || readOnly || !tool.kind.endsWith("-cli")) return;
    const { instanceId, driver } = target(tool);
    if (!isManagedDriverAllowed(config?.managedPolicy, driver)) return;
    const existing = settings.providerInstances[instanceId];
    if (existing && existing.driver !== driver) return;
    setBusy(true);
    const registerAgent = async () => {
      const launch =
        tool.kind === "claude-cli"
          ? { binaryPath: tool.launchPath }
          : {
              source: "local",
              commandPath: tool.launchPath,
              commandArgs: acpArgs(tool),
            };
      const result = await persist({
        operation: "upsert",
        instanceId,
        instance: {
          ...existing,
          driver,
          displayName: existing?.displayName ?? NAMES[tool.kind],
          enabled: true,
          config: { ...fields(existing?.config), ...launch, enabled: true },
        },
      });
      if (result._tag === "Failure")
        toastManager.add({ type: "error", title: gt("Could not update provider instance") });
      else await refreshProviders({ environmentId, input: { instanceId } });
    };
    return registerAgent().finally(() => {
      setBusy(false);
    });
  }
  const isLoading = result.waiting || result._tag === "Initial";
  return (
    <div className="overflow-hidden rounded-xl bg-subcard">
      <div className="flex items-center justify-between gap-2 px-3 py-2">
        <h3 className="text-xs font-medium text-text-muted">{gt("Detected local agents")}</h3>
        <Button
          size="xs"
          variant="secondary"
          disabled={result.waiting}
          onClick={() => registry.refresh(query)}
        >
          {gt("Refresh")}
        </Button>
      </div>
      <div className="divide-y divide-hairline border-t border-hairline">
        {tools.map((tool) => {
          const { instanceId, driver } = target(tool);
          const existing = settings.providerInstances[instanceId];
          const usable =
            tool.kind.endsWith("-cli") &&
            tool.launchPath &&
            isManagedDriverAllowed(config?.managedPolicy, driver);
          const matches =
            (tool.kind === "claude-cli" && !existing) ||
            (existing?.driver === driver &&
              existing.enabled !== false &&
              fields(existing.config).enabled !== false &&
              (tool.kind === "claude-cli"
                ? !fields(existing.config).binaryPath ||
                  fields(existing.config).binaryPath === tool.launchPath
                : matchesLocalCommand(existing.config, tool)));
          return (
            <div key={tool.kind} className="flex items-center justify-between gap-3 px-3 py-2">
              <div className="min-w-0 flex-1">
                <div className="truncate text-xs font-medium text-text-primary">
                  {NAMES[tool.kind]}
                </div>
                <div className="truncate font-mono text-2xs text-text-muted">{tool.executable}</div>
              </div>
              <div className="flex shrink-0 items-center justify-end">
                {usable ? (
                  <Button
                    size="xs"
                    variant={matches ? "secondary" : "outline"}
                    disabled={
                      busy || readOnly || matches || (!!existing && existing.driver !== driver)
                    }
                    onClick={() => void add(tool)}
                  >
                    {matches ? gt("Enabled") : gt("Enable")}
                  </Button>
                ) : (
                  <span className="inline-flex h-6 items-center rounded-full bg-track px-2.5 text-2xs font-medium text-text-muted">
                    {gt("Installed.").replace(/[。.]+$/, "")}
                  </span>
                )}
              </div>
            </div>
          );
        })}
        {!tools.length && (
          <div className="flex items-center gap-2 px-3 py-2 text-xs text-text-muted">
            {isLoading && result._tag !== "Failure" ? <Spinner size="xs" tone="muted" /> : null}
            <span>
              {result._tag === "Failure"
                ? gt("Could not detect local agents")
                : isLoading
                  ? gt("Loading")
                  : gt("No local CLI found")}
            </span>
          </div>
        )}
      </div>
    </div>
  );
}
