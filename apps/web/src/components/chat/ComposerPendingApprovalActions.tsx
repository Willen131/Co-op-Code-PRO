import {
  type ProviderApprovalDecision,
  type ProviderApprovalOption,
  type RuntimeRequestId,
  type ScopedThreadRef,
} from "@coop-code/contracts";
import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@coop-code/client-runtime/state/runtime";
import { msg, useGT, useMessages } from "gt-react";
import { AsyncResult } from "effect/reactivity";
import { useQuietThreadShell, useQuietThreadProjection } from "../../state/entities";
import { useEnvironmentProviders } from "../../state/environments";
import { useManagedPolicy } from "../../state/managedPolicy";
import { useOrchestrationCommand } from "../../state/use-orchestration-command";
import { threadEnvironment } from "../../state/threads";
import { useComposerDraftStore } from "../../composerDraftStore";
import { resolveCompatibleRuntimeMode, resolveRuntimeModeOptions } from "./runtimeModeConfig";
import { memo, useRef, useState } from "react";
import { ChevronDownIcon, TriangleAlertIcon } from "lucide-react";
import { Button } from "../ui/button";
import { ButtonGroup } from "../ui/group";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "../ui/menu";
import { stackedThreadToast, toastManager } from "../ui/toast";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { composerFloatingLayerProps } from "./composerEventScope";

interface ComposerPendingApprovalActionsProps {
  threadRef: ScopedThreadRef | null;
  requestId: RuntimeRequestId;
  isResponding: boolean;
  canRespond: boolean;
  disabled?: boolean | undefined;
  options?: ReadonlyArray<ProviderApprovalOption> | undefined;
  onModeSwitchError?: (message: string | null) => void;
  onRespondToApproval: (
    requestId: RuntimeRequestId,
    decision: ProviderApprovalDecision,
  ) => Promise<unknown>;
}

const STANDARD_APPROVAL_OPTION_LABELS = {
  cancel: msg("Cancel", { $context: "verb, response to an approval request" }),
  decline: msg("Decline", { $context: "verb, response to an approval request" }),
  acceptForSession: msg("Always allow this session"),
  acceptAlways: msg("Always allow"),
  accept: msg("Allow once"),
} as const;

const STANDARD_APPROVAL_RAW_LABELS = {
  cancel: "Cancel",
  decline: "Decline",
  acceptForSession: "Always allow this session",
  acceptAlways: "Always allow",
  accept: "Allow once",
} as const;

const DEFAULT_APPROVAL_OPTIONS = [
  { decision: "cancel", label: STANDARD_APPROVAL_RAW_LABELS.cancel },
  { decision: "decline", label: STANDARD_APPROVAL_RAW_LABELS.decline },
  { decision: "acceptForSession", label: STANDARD_APPROVAL_RAW_LABELS.acceptForSession },
  { decision: "accept", label: STANDARD_APPROVAL_RAW_LABELS.accept },
] satisfies ReadonlyArray<ProviderApprovalOption>;

export const ComposerPendingApprovalActions = memo(function ComposerPendingApprovalActions({
  threadRef,
  requestId,
  isResponding,
  canRespond,
  disabled = false,
  options = DEFAULT_APPROVAL_OPTIONS,
  onModeSwitchError,
  onRespondToApproval,
}: ComposerPendingApprovalActionsProps) {
  const gt = useGT();
  const m = useMessages();
  const inFlightRequestsRef = useRef(new Set<RuntimeRequestId>());
  const [inFlightRequestId, setInFlightRequestId] = useState<RuntimeRequestId | null>(null);
  // Translate built-in and standard local_approval labels; preserve provider-authored custom labels.
  const optionLabel = (option: ProviderApprovalOption) => {
    if (option.label === STANDARD_APPROVAL_RAW_LABELS[option.decision]) {
      return m(STANDARD_APPROVAL_OPTION_LABELS[option.decision]);
    }
    return option.label;
  };
  const blocked = disabled || isResponding || inFlightRequestId === requestId || !canRespond;
  const runResponse = async (action: () => Promise<unknown>) => {
    if (blocked || inFlightRequestsRef.current.has(requestId)) return;
    inFlightRequestsRef.current.add(requestId);
    setInFlightRequestId(requestId);
    await action().finally(() => {
      inFlightRequestsRef.current.delete(requestId);
      setInFlightRequestId((current) => (current === requestId ? null : current));
    });
  };
  const shell = useQuietThreadShell(threadRef);
  const sessions = useQuietThreadProjection(threadRef)?.projection.providerSessions.filter(
    (session) => session.status !== "stopped" && session.status !== "error",
  );
  const canSwitchLive = Boolean(
    sessions?.length &&
    sessions.every((session) => session.capabilities.sessions.supportsRuntimeModeSwitchInSession),
  );
  const currentMode =
    useComposerDraftStore((state) => threadRef && state.getComposerDraft(threadRef)?.runtimeMode) ??
    shell?.runtimeMode;
  const providers = useEnvironmentProviders();
  const provider =
    threadRef &&
    providers
      .get(threadRef.environmentId)
      ?.find((entry) => entry.instanceId === shell?.providerInstanceId);
  const policy = useManagedPolicy(threadRef?.environmentId);
  const setMode = useOrchestrationCommand(threadEnvironment.setRuntimeMode, {
    reportFailure: false,
  });
  const modeOptions =
    shell && provider && options.some((option) => option.decision === "accept")
      ? resolveRuntimeModeOptions(
          resolveCompatibleRuntimeMode(
            shell.runtimeMode,
            provider.supportedRuntimeModes,
          ).modes.filter(
            (mode) => mode !== currentMode && (mode === "auto" || mode === "full-access"),
          ),
          policy,
          m,
        )
      : [];
  const moreOptions = options.filter(
    (option) => option.decision !== "decline" && option.decision !== "accept",
  );
  const renderAction = (option: ProviderApprovalOption) => {
    const button = (
      <Button
        key={option.decision}
        variant={option.decision === "decline" ? "destructive-outline" : "default"}
        size="touch-multiline"
        disabled={blocked}
        aria-description={option.warning}
        onClick={() => {
          void runResponse(() => onRespondToApproval(requestId, option.decision));
        }}
      >
        {option.warning && <TriangleAlertIcon aria-hidden className="size-3.5 shrink-0" />}
        <span className="min-w-0 wrap-anywhere">{optionLabel(option)}</span>
      </Button>
    );
    return option.warning ? (
      <Tooltip key={option.decision}>
        <TooltipTrigger render={button} />
        <TooltipPopup side="top">{option.warning}</TooltipPopup>
      </Tooltip>
    ) : (
      button
    );
  };
  return (
    <>
      {options.filter((option) => option.decision === "decline").map(renderAction)}
      <ButtonGroup className="max-w-full">
        {options.filter((option) => option.decision === "accept").map(renderAction)}
        {moreOptions.length > 0 || modeOptions.length > 0 ? (
          <Menu>
            <MenuTrigger
              disabled={blocked}
              render={
                <Button size="icon" variant="outline" aria-label={gt("More approval options")} />
              }
            >
              <ChevronDownIcon />
            </MenuTrigger>
            <MenuPopup {...composerFloatingLayerProps} side="top" align="end" width="content">
              {moreOptions.map((option) => {
                const item = (
                  <MenuItem
                    key={option.decision}
                    disabled={blocked}
                    aria-description={option.warning}
                    onClick={() => {
                      void runResponse(() => onRespondToApproval(requestId, option.decision));
                    }}
                  >
                    {option.warning ? (
                      <TriangleAlertIcon aria-hidden className="size-3.5 text-warning-foreground" />
                    ) : null}
                    <span className="min-w-0 whitespace-normal wrap-break-word">
                      {optionLabel(option)}
                    </span>
                  </MenuItem>
                );
                return option.warning ? (
                  <Tooltip key={option.decision}>
                    <TooltipTrigger render={item} />
                    <TooltipPopup side="top">{option.warning}</TooltipPopup>
                  </Tooltip>
                ) : (
                  item
                );
              })}
              {moreOptions.length > 0 && modeOptions.length > 0 && <MenuSeparator />}
              {modeOptions.map((option) => (
                <MenuItem
                  key={option.mode}
                  disabled={blocked || Boolean(option.disabledReason)}
                  onClick={() => {
                    if (!threadRef || blocked || option.disabledReason) return;
                    void runResponse(async () => {
                      onModeSwitchError?.(null);
                      if (canSwitchLive) {
                        const changed = await setMode({
                          environmentId: threadRef.environmentId,
                          input: {
                            threadId: threadRef.threadId,
                            runtimeMode: option.mode,
                            createdAt: new Date().toISOString(),
                          },
                        });
                        if (changed._tag !== "Success") {
                          if (!isAtomCommandInterrupted(changed)) {
                            const failure = squashAtomCommandFailure(changed);
                            const message =
                              thrownErrorMessage(failure, m) ??
                              (failure instanceof Error
                                ? failure.message
                                : gt("Failed to switch permissions mode."));
                            if (onModeSwitchError) {
                              onModeSwitchError(message);
                            } else {
                              toastManager.add(
                                stackedThreadToast({
                                  type: "error",
                                  title: gt("Could not switch permissions"),
                                  description: message,
                                }),
                              );
                            }
                          }
                          return;
                        }
                        useComposerDraftStore.getState().setRuntimeMode(threadRef, option.mode);
                        await onRespondToApproval(requestId, "accept");
                        return;
                      }
                      const approval = await onRespondToApproval(requestId, "accept");
                      if (!AsyncResult.isAsyncResult(approval) || !AsyncResult.isSuccess(approval))
                        return;
                      useComposerDraftStore.getState().setRuntimeMode(threadRef, option.mode);
                    });
                  }}
                >
                  <option.icon aria-hidden className="size-4 shrink-0" />
                  <span className="grid min-w-0 gap-0.5 whitespace-normal">
                    <span>{gt("Allow and switch to {mode}", { mode: option.label })}</span>
                    <span className="text-xs text-muted-foreground">
                      {option.disabledReason ?? option.description}{" "}
                      {!option.disabledReason &&
                        !canSwitchLive &&
                        gt("Applies from the next turn without interrupting this turn.")}
                    </span>
                  </span>
                </MenuItem>
              ))}
            </MenuPopup>
          </Menu>
        ) : null}
      </ButtonGroup>
    </>
  );
});
