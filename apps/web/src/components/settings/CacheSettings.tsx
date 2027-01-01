import { useAtomValue } from "@effect/atom-react";
import {
  AuthOrchestrationOperateScope,
  type CacheStorageId,
  type CacheStorageItem,
  type EnvironmentId,
} from "@coop-code/contracts";
import { msg, useGT, useMessages } from "gt-react";
import { useState } from "react";
import { useCopyToClipboard } from "../../hooks/useCopyToClipboard";
import { formatBytes } from "../../lib/formatBytes";
import { ensureLocalApi } from "../../localApi";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { serverEnvironment } from "../../state/server";
import { useEnvironmentScope } from "../../state/session";
import { shellEnvironment } from "../../state/shell";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { toastManager } from "../ui/toast";
import { useSettingsScope } from "./SettingsScopeContext";
import { settingsScopeEnvironmentLabel } from "./settingsScopeAxis";
import {
  SettingsPageContainer,
  SettingsRow,
  SettingsSection,
  useSettingsSearchTarget,
} from "./settingsLayout";

const cacheLabels: Record<
  CacheStorageId,
  { title: string; description: string; clearable: boolean }
> = {
  modelPrices: {
    title: msg("Model price cache"),
    description: msg("Downloaded LiteLLM prices used by Usage, including offline estimates."),
    clearable: true,
  },
  pullRequests: {
    title: msg("Pull request cache"),
    description: msg("Saved pull request summaries and details."),
    clearable: true,
  },
  registryIndex: {
    title: msg("ACP Registry cache"),
    description: msg("Downloaded catalog of available ACP agents."),
    clearable: true,
  },
  appIcons: {
    title: msg("App icon cache"),
    description: msg("Generated icons for installed apps."),
    clearable: true,
  },
  cargoTargets: {
    title: msg("Cargo build cache"),
    description: msg("Build files for managed worktrees. Active builds keep their files."),
    clearable: true,
  },
  scratchSessions: {
    title: msg("No-project session cache"),
    description: msg("Generated folders for conversations without a project."),
    clearable: false,
  },
};

export function CacheRow({
  showEnvironment = false,
  item,
  environmentId,
  environmentLabel,
  canClear,
  canOpenFolder,
  refresh,
}: {
  showEnvironment?: boolean;
  item: CacheStorageItem;
  environmentId: EnvironmentId;
  environmentLabel: string;
  canClear: boolean;
  canOpenFolder: boolean;
  refresh: () => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [pending, setPending] = useState(false);
  const clearCache = useAtomCommand(serverEnvironment.clearCacheStorage, { reportFailure: false });
  const openInFileManager = useAtomCommand(shellEnvironment.openInEditor, { reportFailure: false });
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    onError: () => toastManager.add({ type: "error", title: gt("Failed to copy path") }),
  });
  const label = cacheLabels[item.id];
  const indexes = item.id === "scratchSessions" && item.directory === "coop-checkpoint-indexes";
  const cache = indexes ? gt("Git checkpoint indexes") : messages(label.title);
  const title = showEnvironment
    ? gt("{cache} ({environment})", { cache, environment: environmentLabel })
    : cache;
  const offerOpen = canOpenFolder && (item.directoryAvailable ?? (item.bytes ?? 0) > 0);

  if (indexes) {
    return (
      <SettingsRow
        title={title}
        description={gt(
          "Total across projects. Use storage cleanup to remove unused indexes. Active checkpoints are protected.",
        )}
        control={
          <span className="text-xs tabular-nums text-muted-foreground">
            {item.bytes === null ? gt("Size unavailable") : formatBytes(item.bytes)}
          </span>
        }
      />
    );
  }

  const openFolder = async () => {
    const result = await openInFileManager({
      environmentId,
      input: { editor: "file-manager", cwd: item.directory },
    });
    if (result._tag === "Failure") {
      toastManager.add({
        type: "error",
        title: gt("Could not open the folder."),
        description: item.directory,
      });
    }
  };

  const clear = async () => {
    setPending(true);
    const confirmAndClear = async () => {
      const confirmed = await ensureLocalApi().dialogs.confirm(
        gt("Clear {cache} on {environment}?", { cache: title, environment: environmentLabel }),
        { variant: "destructive" },
      );
      if (!confirmed) return;
      const result = await clearCache({ environmentId, input: { id: item.id } });
      refresh();
      toastManager.add({
        type: result._tag === "Success" ? "success" : "error",
        title: result._tag === "Success" ? gt("Cache cleared") : gt("Could not clear the cache."),
      });
    };
    return confirmAndClear()
      .catch(() => {
        toastManager.add({ type: "error", title: gt("Could not clear the cache.") });
      })
      .finally(() => {
        setPending(false);
      });
  };

  return (
    <SettingsRow
      title={title}
      description={
        <>
          {messages(label.description)}
          <bdi className="mt-1 block break-all font-mono text-xs text-muted-foreground" dir="ltr">
            {item.directory}
          </bdi>
        </>
      }
      control={
        <div className="flex flex-wrap items-center gap-2">
          <span
            className={
              item.bytes === null
                ? "text-xs tabular-nums text-muted-foreground"
                : item.bytes === 0
                  ? "rounded-full border border-accent-border bg-accent-soft px-2.5 py-0.5 text-xs font-medium tabular-nums text-accent-soft-fg"
                  : "rounded-full bg-track px-2.5 py-0.5 text-xs font-medium tabular-nums text-text-secondary"
            }
          >
            {item.bytes === null ? gt("Size unavailable") : formatBytes(item.bytes)}
          </span>
          {label.clearable ? (
            <>
              <Button
                size="sm-pill"
                variant="outline"
                aria-description={item.directory}
                onClick={() =>
                  offerOpen ? void openFolder() : copyToClipboard(item.directory, undefined)
                }
              >
                {offerOpen ? gt("Open folder") : isCopied ? gt("Copied") : gt("Copy path")}
              </Button>
              <Button
                size="sm-pill"
                variant="outline"
                disabled={!canClear || !item.bytes || pending}
                aria-label={gt("Clear {cache}", { cache: title })}
                onClick={() => void clear()}
              >
                {pending ? gt("Clearing…") : gt("Clear cache")}
              </Button>
            </>
          ) : (
            <>
              <Button
                size="sm-pill"
                variant="outline"
                aria-description={item.directory}
                onClick={() => copyToClipboard(item.directory, undefined)}
              >
                {isCopied ? gt("Copied") : gt("Copy path")}
              </Button>
              <Button
                size="sm-pill"
                variant="outline"
                disabled={!offerOpen}
                aria-description={item.directory}
                onClick={() => void openFolder()}
              >
                {gt("Open folder")}
              </Button>
            </>
          )}
        </div>
      }
    />
  );
}

function EnvironmentCache({
  environmentId,
  hasFileManager,
  label,
}: {
  environmentId: EnvironmentId;
  hasFileManager: boolean;
  label: string;
}) {
  const gt = useGT();
  const query = serverEnvironment.cacheStorage({ environmentId, input: {} });
  const caches = useAtomValue(query);
  const canClear = useAtomValue(serverEnvironment.clearCacheStorage.permissionAtom(environmentId));
  const canOperate = useEnvironmentScope(environmentId, AuthOrchestrationOperateScope);
  const refresh = () => appAtomRegistry.refresh(query);

  return (
    <SettingsSection title={label}>
      {caches._tag === "Success" ? (
        caches.value.map((item) => (
          <CacheRow
            key={JSON.stringify([item.id, item.directory])}
            item={item}
            environmentId={environmentId}
            environmentLabel={label}
            canClear={canClear}
            canOpenFolder={hasFileManager && canOperate}
            refresh={refresh}
          />
        ))
      ) : (
        <SettingsRow
          title={
            caches._tag === "Failure" ? gt("Could not read cache folders.") : gt("Loading caches…")
          }
          control={
            caches._tag === "Failure" && (
              <Button size="sm-pill" variant="outline" onClick={refresh}>
                {gt("Retry")}
              </Button>
            )
          }
        />
      )}
    </SettingsSection>
  );
}

export function CacheSettings() {
  return (
    <SettingsPageContainer>
      <CacheEnvironments />
    </SettingsPageContainer>
  );
}

function CacheEnvironments() {
  const gt = useGT();
  const { connectedEnvironments: environments } = useSettingsScope();
  const target = useSettingsSearchTarget<HTMLDivElement>("cache-storage");
  return (
    <div id="cache-storage" ref={target} tabIndex={-1} className="space-y-8">
      {environments.length > 0 ? (
        environments.map((environment) => (
          <EnvironmentCache
            key={environment.environmentId}
            environmentId={environment.environmentId}
            hasFileManager={
              environment.serverConfig?.availableEditors.includes("file-manager") === true
            }
            label={settingsScopeEnvironmentLabel(environment, environments)}
          />
        ))
      ) : (
        <p className="rounded-xl bg-subcard px-4 py-3 text-sm text-muted-foreground">
          {gt("Connect an environment to view its caches.")}
        </p>
      )}
    </div>
  );
}
