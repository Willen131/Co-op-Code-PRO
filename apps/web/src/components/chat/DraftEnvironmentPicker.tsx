import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import { AuthEnvironmentMaintainScope, type EnvironmentId } from "@coop-code/contracts";
import { useGT, useMessages } from "gt-react";
import { ChevronDownIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import type { DraftId } from "~/composerDraftStore";
import { desktopLocalBackendId } from "~/connection/desktopLocal";
import { isLocalEnvironmentDisabled } from "~/localEnvironment";
import { appAtomRegistry } from "~/rpc/atomRegistry";
import { applyWslEnableSelection, desktopWslAccessStateAtom } from "~/state/desktopWslState";
import type { EnvironmentPresentation } from "~/state/environments";
import { environmentPresentations } from "~/state/presentation";
import { useEnvironmentQuery } from "~/state/query";
import { useEnvironmentScope } from "~/state/session";
import { waitForAtomValue } from "~/state/waitForAtomValue";
import type { EnvironmentOption } from "../BranchToolbar.logic";
import { EnvironmentMachineIcon } from "../EnvironmentMachineIcon";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuTrigger } from "../ui/menu";
import { stackedThreadToast, toastManager } from "../ui/toast";

interface WslStart {
  readonly draftId: DraftId;
  readonly originEnvironmentId: EnvironmentId;
  readonly workspaceKey: string | undefined;
  readonly backendId: string;
}

export function useDraftEnvironmentPicker({
  draftId,
  environmentId,
  primaryEnvironmentId,
  environments,
  options,
  workspaceKey,
  autoLabel,
  onAuto,
  onChange,
}: {
  readonly draftId: DraftId | null;
  readonly environmentId: EnvironmentId;
  readonly primaryEnvironmentId: EnvironmentId | null;
  readonly environments: ReadonlyMap<EnvironmentId, EnvironmentPresentation>;
  readonly options: readonly EnvironmentOption[];
  readonly workspaceKey?: string | undefined;
  readonly autoLabel?: string | undefined;
  readonly onAuto?: (() => void) | undefined;
  readonly onChange: (id: EnvironmentId) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const canMaintain = useEnvironmentScope(primaryEnvironmentId, AuthEnvironmentMaintainScope);
  const bridge = window.desktopBridge;
  const canDiscoverWsl =
    draftId !== null && bridge?.getClientPlatform?.() === "win32" && !isLocalEnvironmentDisabled();
  const [discoverWsl, setDiscoverWsl] = useState(false);
  const [pending, setPending] = useState<WslStart | null>(null);
  const startInFlight = useRef(false);
  const appliedStart = useRef<WslStart | null>(null);
  const wsl = useEnvironmentQuery(
    canDiscoverWsl && discoverWsl ? desktopWslAccessStateAtom : null,
    messages,
  );
  const wslState = wsl.data;
  const active = options.find((option) => option.environmentId === environmentId);
  const hasWslEnvironment = options.some((option) => {
    const target = environments.get(option.environmentId)?.entry.target;
    return target && desktopLocalBackendId(target)?.startsWith("wsl:");
  });
  const readyWslId = pending
    ? options.find((option) => {
        const target = environments.get(option.environmentId)?.entry.target;
        return target && desktopLocalBackendId(target) === pending.backendId;
      })?.environmentId
    : undefined;
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- selects the WSL machine after the desktop catalog connects it to the current draft
  useEffect(() => {
    if (!pending || !readyWslId || appliedStart.current === pending) return;
    if (
      pending.draftId !== draftId ||
      pending.originEnvironmentId !== environmentId ||
      pending.workspaceKey !== workspaceKey
    )
      return;
    appliedStart.current = pending;
    onChange(readyWslId);
  }, [pending, readyWslId, draftId, environmentId, workspaceKey, onChange]);

  const enableWsl = async (distro: string | null) => {
    if (
      !draftId ||
      !bridge ||
      !canMaintain ||
      !wslState ||
      wslState.wslOnly ||
      startInFlight.current
    )
      return;
    startInFlight.current = true;
    const request = {
      draftId,
      originEnvironmentId: environmentId,
      workspaceKey,
      backendId: `wsl:${distro ?? "default"}`,
    };
    setPending(request);
    const connectWsl = async () => {
      const next = wslState.enabled
        ? await bridge.setWslBackendEnabled(true)
        : await applyWslEnableSelection({
            bridge,
            mode: "both",
            nextDistro: distro,
            persistedDistro: wslState.distro,
          });
      if (next.preflightError) throw new Error(next.preflightError);
      const connected = await waitForAtomValue({
        registry: appAtomRegistry,
        atom: environmentPresentations.presentationsAtom,
        predicate: (entries) =>
          [...entries.values()].some(
            (entry) =>
              desktopLocalBackendId(entry.entry.target) === request.backendId &&
              entry.connection.phase === "connected",
          ),
        timeoutMs: 45_000,
      });
      if (!connected) throw new Error(gt("The selected environment is not connected."));
    };
    return connectWsl()
      .catch((error) => {
        setPending((current) => (current === request ? null : current));
        toastManager.add(
          stackedThreadToast({
            type: "error",
            title: gt("Could not switch machine"),
            description: thrownErrorMessage(error, messages) ?? gt("An error occurred."),
          }),
        );
      })
      .finally(() => {
        startInFlight.current = false;
      });
  };

  const starting =
    !readyWslId &&
    pending?.draftId === draftId &&
    pending.originEnvironmentId === environmentId &&
    pending.workspaceKey === workspaceKey;
  const installedDistros =
    !hasWslEnvironment && wslState?.available && !wslState.wslOnly
      ? wslState.distros.filter(
          (entry) =>
            !wslState.enabled ||
            (wslState.distro === null ? entry.isDefault : entry.name === wslState.distro),
        )
      : [];
  return {
    label: starting ? gt("Starting WSL…") : (autoLabel ?? active?.label ?? gt("This computer")),
    machine: active?.machine ?? ("desktop" as const),
    value: autoLabel ? "" : environmentId,
    options,
    onChange,
    onAuto,
    available: options.length > 1 || onAuto !== undefined || canDiscoverWsl,
    installedDistros,
    canMaintain,
    starting,
    error: wsl.error,
    discover: () => setDiscoverWsl(true),
    cancelStart: () => setPending(null),
    enable: (name: string) => void enableWsl(wslState?.enabled ? wslState.distro : name),
  };
}

export function DraftEnvironmentPicker({
  picker,
  card = false,
}: {
  readonly picker: ReturnType<typeof useDraftEnvironmentPicker>;
  readonly card?: boolean;
}) {
  const gt = useGT();
  const content = (
    <>
      <EnvironmentMachineIcon kind={picker.machine} aria-hidden />
      <span className="truncate">{picker.label}</span>
    </>
  );
  if (!picker.available) {
    return (
      <Button
        size={card ? "hero" : "xs"}
        variant="ghost-muted"
        render={<span />}
        className={
          card ? "pointer-events-none w-full justify-start" : "pointer-events-none min-w-0"
        }
      >
        {content}
      </Button>
    );
  }
  return (
    <Menu
      onOpenChange={(open) => {
        if (open) picker.discover();
      }}
    >
      <MenuTrigger
        render={
          <Button
            size={card ? "hero" : "xs"}
            variant="ghost-muted"
            className={card ? "w-full justify-start" : "min-w-0"}
            aria-label={gt("Choose environment")}
          />
        }
      >
        {content}
        <ChevronDownIcon aria-hidden className={card ? "ml-auto" : undefined} />
      </MenuTrigger>
      <MenuPopup align="start">
        {picker.onAuto && (
          <MenuItem
            onClick={() => {
              picker.cancelStart();
              picker.onAuto?.();
            }}
          >
            {gt("Auto-select environment")}
          </MenuItem>
        )}
        <MenuRadioGroup
          value={picker.value}
          onValueChange={(value) => {
            const option = picker.options.find((entry) => entry.environmentId === value);
            if (option) picker.onChange(option.environmentId);
          }}
        >
          {picker.options.map((option) => (
            <MenuRadioItem
              key={option.environmentId}
              value={option.environmentId}
              closeOnClick
              onClick={picker.cancelStart}
            >
              <span className="flex items-center gap-2">
                <EnvironmentMachineIcon kind={option.machine} aria-hidden />
                <span className="truncate">{option.label}</span>
              </span>
            </MenuRadioItem>
          ))}
        </MenuRadioGroup>
        {picker.installedDistros.map((distro) => (
          <MenuItem
            key={distro.name}
            disabled={picker.starting || !picker.canMaintain}
            onClick={() => picker.enable(distro.name)}
          >
            <EnvironmentMachineIcon kind="linux" aria-hidden />
            {gt("Enable WSL ({distro})", { distro: distro.name })}
          </MenuItem>
        ))}
        {picker.error && <MenuItem disabled>{picker.error}</MenuItem>}
      </MenuPopup>
    </Menu>
  );
}
