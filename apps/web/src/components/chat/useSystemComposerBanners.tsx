import { T, msg, useGT } from "gt-react";
import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import { m } from "~/i18n/messages";
import { useStableCallback } from "../../hooks/useStableCallback";
import { type EnvironmentId } from "@coop-code/contracts";
import { type EnvironmentConnectionPresentation } from "@coop-code/client-runtime/connection";
import { useState } from "react";
import { useNavigate } from "@tanstack/react-router";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@coop-code/client-runtime/state/runtime";
import { WifiOffIcon } from "lucide-react";
import { stackedThreadToast, toastManager } from "../ui/toast";
import { environmentCatalog } from "../../connection/catalog";
import { ConnectionDiagnosisHeadline } from "../settings/ConnectionDiagnosisDetails";
import { isDesktopLocalConnectionTarget } from "../../connection/desktopLocal";
import {
  useEnvironmentDisconnectDelay,
  useEnvironmentStateHeldFor,
} from "../../hooks/useEnvironmentDisconnectDelay";
import { type EnvironmentPresentation } from "../../state/environments";
import type { ComposerBannerStackItem } from "./ComposerBannerStack";
import { ENVIRONMENT_RECONNECT_WARNING_GRACE_MS } from "../ChatView.logic";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { useAutoBalanceUpdateBanner } from "./useAutoBalanceUpdateBanner";

export type EnvironmentUnavailableState = {
  readonly environmentId: EnvironmentId;
  readonly label: string;
  readonly connection: EnvironmentConnectionPresentation;
};

interface SystemComposerBannersInput {
  readonly activeEnvironment: EnvironmentPresentation | null;
  readonly activeEnvironmentUnavailable: boolean;
  readonly activeEnvironmentUnavailableState: EnvironmentUnavailableState | null;
  readonly autoUpdateEnvironments: ReadonlyArray<EnvironmentPresentation>;
}

/**
 * The composer banners about the machine itself: offline or reconnecting,
 * and version mismatches on machines used by automatic environment selection.
 */
export function useSystemComposerBanners(input: SystemComposerBannersInput) {
  const {
    activeEnvironment,
    activeEnvironmentUnavailable,
    activeEnvironmentUnavailableState,
    autoUpdateEnvironments,
  } = input;
  const gt = useGT();
  const navigate = useNavigate();
  const retryEnvironment = useAtomCommand(environmentCatalog.retryNow, { reportFailure: false });
  const setEnvironmentEnabled = useAtomCommand(environmentCatalog.setEnabled, {
    reportFailure: false,
  });
  const activeEnvironmentConnectionPhase = activeEnvironment?.connection.phase ?? "available";
  const activeReconnectingEnvironmentId =
    activeEnvironmentConnectionPhase === "connecting" ||
    activeEnvironmentConnectionPhase === "reconnecting"
      ? (activeEnvironment?.environmentId ?? null)
      : null;
  // Each reconnect attempt gets its own grace period, including a later one to
  // the same environment.
  const reconnectWarningGraceElapsed = useEnvironmentStateHeldFor(
    activeReconnectingEnvironmentId,
    ENVIRONMENT_RECONNECT_WARNING_GRACE_MS,
  );
  const handleReconnectActiveEnvironment = async (environmentId: EnvironmentId) => {
    // A retry does nothing while the environment is switched off.
    const result =
      activeEnvironment?.entry.enabled === false
        ? await setEnvironmentEnabled({ environmentId, enabled: true })
        : await retryEnvironment(environmentId);
    if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
      const error = squashAtomCommandFailure(result);
      toastManager.add(
        stackedThreadToast({
          type: "error",
          title: m(msg("Could not reconnect environment")),
          description: thrownErrorMessage(error, m) ?? m(msg("Failed to reconnect.")),
        }),
      );
    }
  };
  const handleReconnectActiveEnvironmentStable = useStableCallback(
    handleReconnectActiveEnvironment,
  );
  const disconnectDelayElapsed = useEnvironmentDisconnectDelay(
    activeEnvironmentUnavailable && activeEnvironment ? activeEnvironment.environmentId : null,
  );
  const canDisconnectActiveEnvironment =
    disconnectDelayElapsed &&
    activeEnvironment !== null &&
    activeEnvironment.entry.target._tag !== "PrimaryConnectionTarget" &&
    !isDesktopLocalConnectionTarget(activeEnvironment.entry.target);
  const [disconnectingEnvironment, setDisconnectingEnvironment] = useState(false);
  const handleDisconnectActiveEnvironment = async (environmentId: EnvironmentId) => {
    setDisconnectingEnvironment(true);
    const result = await setEnvironmentEnabled({ environmentId, enabled: false });
    setDisconnectingEnvironment(false);
    if (result._tag === "Failure") {
      if (!isAtomCommandInterrupted(result)) {
        const error = squashAtomCommandFailure(result);
        toastManager.add(
          stackedThreadToast({
            type: "error",
            title: m(msg("Could not disconnect server")),
            description: thrownErrorMessage(error, m) ?? m(msg("Failed to disconnect.")),
          }),
        );
      }
      return;
    }
    void navigate({ to: "/", replace: true });
  };
  const handleDisconnectActiveEnvironmentStable = useStableCallback(
    handleDisconnectActiveEnvironment,
  );
  const autoBalanceUpdateBanner = useAutoBalanceUpdateBanner(autoUpdateEnvironments);
  const items: ComposerBannerStackItem[] = [];
  const unavailableConnection = activeEnvironmentUnavailableState?.connection ?? null;
  const disconnectAction =
    canDisconnectActiveEnvironment && activeEnvironmentUnavailableState ? (
      <Button
        size="xs"
        variant="ghost"
        disabled={disconnectingEnvironment}
        title={gt("Hide this server's threads. Switch it on again in Environments.")}
        onClick={() =>
          void handleDisconnectActiveEnvironmentStable(
            activeEnvironmentUnavailableState.environmentId,
          )
        }
      >
        <T>Disconnect server</T>
      </Button>
    ) : undefined;
  const environmentReconnecting =
    unavailableConnection !== null &&
    (unavailableConnection.phase === "connecting" ||
      unavailableConnection.phase === "reconnecting");
  const awaitingApproval = unavailableConnection?.awaitingApproval === true;
  const suppressUnavailableBanner =
    environmentReconnecting && !awaitingApproval && !reconnectWarningGraceElapsed;
  const showUnavailableBanner =
    activeEnvironmentUnavailableState !== null &&
    unavailableConnection !== null &&
    !suppressUnavailableBanner;
  if (showUnavailableBanner) {
    items.push({
      id: `environment-unavailable:${activeEnvironmentUnavailableState.environmentId}`,
      variant: unavailableConnection.phase === "error" ? "error" : "warning",
      group: "environment",
      icon: <WifiOffIcon />,
      title: awaitingApproval
        ? gt("{environment} is waiting to approve this device", {
            environment: activeEnvironmentUnavailableState.label,
          })
        : environmentReconnecting
          ? gt("{environment} is reconnecting", {
              environment: activeEnvironmentUnavailableState.label,
            })
          : gt("{environment} is offline", {
              environment: activeEnvironmentUnavailableState.label,
            }),
      description: awaitingApproval ? (
        (unavailableConnection.error ?? undefined)
      ) : activeEnvironment ? (
        <ConnectionDiagnosisHeadline environment={activeEnvironment} />
      ) : undefined,
      actions: (
        <>
          {unavailableConnection.phase !== "connecting" ? (
            <Button
              size="xs"
              variant="ghost"
              onClick={() =>
                void handleReconnectActiveEnvironmentStable(
                  activeEnvironmentUnavailableState.environmentId,
                )
              }
            >
              {environmentReconnecting ? gt("Retry now") : gt("Reconnect")}
            </Button>
          ) : null}
          {disconnectAction}
        </>
      ),
    });
  }
  if (autoBalanceUpdateBanner) items.push(autoBalanceUpdateBanner);
  return items;
}
