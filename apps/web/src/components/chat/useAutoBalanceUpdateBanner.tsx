import { T, useGT, useMessages } from "gt-react";
import { useState } from "react";
import { ArrowUpCircleIcon } from "lucide-react";

import type { EnvironmentPresentation } from "~/state/environments";
import {
  buildVersionMismatchDismissalKey,
  dismissVersionMismatch,
  isVersionMismatchDismissed,
  manualServerUpdateCommand,
  resolveServerConfigVersionMismatch,
} from "~/versionSkew";
import { InlineButton } from "../ui/button";
import { Popover, PopoverPopup, PopoverTrigger } from "../ui/popover";
import type { ComposerBannerStackItem } from "./ComposerBannerStack";

export function useAutoBalanceUpdateBanner(
  environments: readonly EnvironmentPresentation[],
): ComposerBannerStackItem | null {
  const gt = useGT();
  const m = useMessages();
  const [dismissed, setDismissed] = useState<ReadonlySet<string>>(() => new Set());
  const machines = environments.flatMap(({ environmentId, label, serverConfig }) => {
    const mismatch = resolveServerConfigVersionMismatch(serverConfig, m);
    if (mismatch === null) return [];
    const dismissKey = buildVersionMismatchDismissalKey(environmentId, mismatch);
    if (dismissed.has(dismissKey) || isVersionMismatchDismissed(dismissKey)) return [];
    const installation = serverConfig?.environment.capabilities.serverInstallation;
    return [
      {
        label,
        dismissKey,
        command: manualServerUpdateCommand(mismatch.clientVersion, installation),
      },
    ];
  });
  if (machines.length === 0) return null;

  const title = gt(
    "{count, plural, one {Update available for {count} machine} other {Update available for {count} machines}}",
    { count: machines.length },
  );
  return {
    id: "auto-balance-version-mismatch",
    variant: "default",
    group: "environment",
    icon: <ArrowUpCircleIcon />,
    title: (
      <Popover>
        <PopoverTrigger
          render={<InlineButton />}
          className="max-w-full"
          aria-label={gt("{title}. View machines", { title })}
        >
          <span className="min-w-0 truncate">{title}</span>
        </PopoverTrigger>
        <PopoverPopup side="top" align="start" width="md">
          <div className="space-y-3 text-xs">
            {machines.map(({ label, dismissKey, command }) => (
              <div key={dismissKey} className="space-y-1">
                <div className="font-medium">{label}</div>
                <div className="text-muted-foreground">
                  <T>Manual update required</T>
                </div>
                <code className="block break-all select-text">{command}</code>
              </div>
            ))}
          </div>
        </PopoverPopup>
      </Popover>
    ),
    dismissLabel: gt("Dismiss update notice"),
    onDismiss: () => {
      const next = new Set(dismissed);
      for (const { dismissKey } of machines) {
        dismissVersionMismatch(dismissKey);
        next.add(dismissKey);
      }
      setDismissed(next);
    },
  };
}
