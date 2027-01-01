import {
  memo,
  useState,
  type MouseEventHandler,
  type PointerEventHandler,
  type ReactNode,
  type Ref,
} from "react";
import { msg, useGT, useMessages } from "gt-react";
import {
  CheckIcon,
  ChevronLeftIcon,
  Minimize2Icon,
  PlayIcon,
  CornerUpRightIcon,
  ListPlusIcon,
} from "lucide-react";
import { useEnvironmentIdentificationMode } from "~/hooks/useSettings";
import { useStableCallback } from "~/hooks/useStableCallback";
import type { MessageResolver } from "~/i18n/messages";
import { formatContextWindowTokens } from "~/lib/contextWindow";
import { cn, isMacPlatform } from "~/lib/utils";
import { useShortcutModifierState } from "../../shortcutModifierState";
import { StageBackdropButtonArt, useSidebarStageBackdropVariant } from "../SidebarStageBackdrop";
import { Button } from "../ui/button";
import { Spinner } from "../ui/spinner";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import {
  alternateComposerDispatchAction,
  resolveComposerDispatchMode,
} from "@coop-code/client-runtime/state/composer-dispatch";
import { useStopPhase, type ComposerStopHandle, type StopPhase } from "./useComposerStopPhase";

export type { ComposerStopHandle };

interface PendingActionState {
  questionIndex: number;
  isLastQuestion: boolean;
  canAdvance: boolean;
  isResponding: boolean;
  isComplete: boolean;
}

interface ComposerPrimaryActionsProps {
  /** Footer controls (dictation) that always sit right before the primary button. */
  children?: ReactNode;
  compact: boolean;
  canOperateThread: boolean;
  pendingAction: PendingActionState | null;
  isRunning: boolean;
  canInterrupt: boolean;
  threadKey?: string | null;
  runId?: string | null;
  followUpBehavior?: "queue" | "steer";
  canSteer?: boolean;
  alternateShortcutLabel?: string | null;
  stopShortcutLabel?: string | null;
  /** Dictation is running; Send finishes it and submits once the transcript lands. */
  voiceInputActive?: boolean;
  isSendBusy: boolean;
  sendDisabledReason: string | null;
  isEnvironmentUnavailable: boolean;
  isPreparingWorktree: boolean;
  hasSendableContent: boolean;
  canResume?: boolean;
  preserveComposerFocusOnPointerDown?: boolean;
  isEditingQueuedMessage?: boolean;
  onSubmitMessage?: MouseEventHandler<HTMLButtonElement>;
  onResume?: () => void;
  onPreviousPendingQuestion: () => void;
  onInterrupt: () => unknown;
  stopRef?: Ref<ComposerStopHandle | null> | undefined;
  compactBeforeSendTokens?: number | null;
  hideCompactToggle?: boolean;
  keepFullHistory?: boolean;
  onToggleKeepFullHistory?: () => void;
}

const formatPendingPrimaryActionLabel = (
  input: {
    compact: boolean;
    isLastQuestion: boolean;
    isResponding: boolean;
    questionIndex: number;
  },
  resolve: MessageResolver,
) => {
  if (input.isResponding) {
    return resolve(msg("Submitting..."));
  }
  if (input.compact) {
    return input.isLastQuestion
      ? resolve(msg("Submit", { $context: "verb, submits answers" }))
      : resolve(msg("Next", { $context: "button that goes to the next question" }));
  }
  if (!input.isLastQuestion) {
    return resolve(msg("Next question"));
  }
  return input.questionIndex > 0 ? resolve(msg("Submit answers")) : resolve(msg("Submit answer"));
};

const messageActionPillClassName =
  "inline-flex shrink-0 cursor-pointer items-center justify-center gap-1.5 whitespace-nowrap rounded-full bg-cta font-medium text-base text-cta-fg outline-none transition-opacity hover:opacity-90 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background disabled:pointer-events-none disabled:bg-track disabled:text-text-faint sm:text-sm";

const preventPointerFocus: PointerEventHandler<HTMLElement> = (event) => {
  event.preventDefault();
};

function StopGenerationButton({
  stopPhase,
  canOperateThread,
  stopShortcutLabel,
  preserveComposerFocusOnPointerDown,
  onStopClick,
}: {
  stopPhase: StopPhase;
  canOperateThread: boolean;
  stopShortcutLabel: string | null;
  preserveComposerFocusOnPointerDown: boolean;
  onStopClick: () => void;
}) {
  const gt = useGT();
  const isStopDisabled = stopPhase === "pending";
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            className="flex size-8 shrink-0 cursor-pointer items-center justify-center rounded-full bg-cta text-cta-fg transition-colors duration-120 enabled:hover:bg-cta-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring disabled:cursor-default disabled:opacity-64 motion-reduce:transition-none [&_svg]:pointer-events-none"
            onPointerDown={preserveComposerFocusOnPointerDown ? preventPointerFocus : undefined}
            disabled={!canOperateThread || isStopDisabled}
            onClick={() => {
              if (!canOperateThread || isStopDisabled) return;
              onStopClick();
            }}
            aria-label={stopPhase === "pending" ? gt("Stopping") : gt("Stop generation")}
          />
        }
      >
        <svg width="12" height="12" viewBox="0 0 12 12" fill="currentColor" aria-hidden="true">
          <rect x="2" y="2" width="8" height="8" rx="1.5" />
        </svg>
      </TooltipTrigger>
      <TooltipPopup>
        {stopPhase === "pending"
          ? gt("Stopping…")
          : `${gt("Interrupt", { $context: "verb, stops the running agent" })}${stopShortcutLabel ? ` (${stopShortcutLabel})` : ""}`}
      </TooltipPopup>
    </Tooltip>
  );
}

/** The collapsed mobile composer's Stop, shown in place of `children` while a turn can be stopped. */
export function CollapsedComposerStopAction({
  children,
  stopShortcutLabel = null,
  canOperateThread,
  canInterrupt,
  threadKey = null,
  runId,
  isRunning = true,
  isEnvironmentUnavailable = false,
  hasSendableContent,
  isEditingQueuedMessage,
  onInterrupt,
  stopRef,
}: {
  children: ReactNode;
  stopShortcutLabel?: string | null;
  canOperateThread: boolean;
  canInterrupt: boolean;
  threadKey?: string | null;
  runId: string | null;
  isRunning?: boolean;
  isEnvironmentUnavailable?: boolean;
  hasSendableContent: boolean;
  isEditingQueuedMessage: boolean;
  onInterrupt: () => unknown;
  stopRef?: Ref<ComposerStopHandle | null> | undefined;
}) {
  const [stopPhase, triggerStop] = useStopPhase({
    threadKey,
    runId,
    canInterrupt,
    canOperateThread,
    isEnvironmentUnavailable,
    isRunning,
    onInterrupt,
    stopRef,
  });
  const guardLandedClick: MouseEventHandler = (event) => {
    if (stopPhase === "landed") event.stopPropagation();
  };
  if (
    !(canInterrupt || stopPhase === "pending" || stopPhase === "timedOut") ||
    hasSendableContent ||
    isEditingQueuedMessage
  ) {
    return (
      <span className="contents" onClickCapture={guardLandedClick}>
        {children}
      </span>
    );
  }
  return (
    <span
      data-chat-composer-transition-actions="true"
      data-chat-composer-collapsed-controls="true"
      className="flex shrink-0"
    >
      <StopGenerationButton
        stopPhase={stopPhase}
        canOperateThread={canOperateThread}
        stopShortcutLabel={stopShortcutLabel}
        preserveComposerFocusOnPointerDown
        onStopClick={() => triggerStop(onInterrupt, true)}
      />
    </span>
  );
}

export const ComposerPrimaryActions = memo(function ComposerPrimaryActions({
  children,
  compact,
  canOperateThread,
  pendingAction,
  isRunning,
  canInterrupt,
  threadKey = null,
  runId = null,
  followUpBehavior = "steer",
  canSteer = true,
  alternateShortcutLabel = null,
  stopShortcutLabel = null,
  voiceInputActive = false,
  isSendBusy,
  sendDisabledReason,
  isEnvironmentUnavailable,
  isPreparingWorktree,
  hasSendableContent,
  canResume = false,
  preserveComposerFocusOnPointerDown = false,
  isEditingQueuedMessage = false,
  onSubmitMessage,
  onResume,
  onPreviousPendingQuestion,
  onInterrupt,
  stopRef,
  compactBeforeSendTokens = null,
  hideCompactToggle = false,
  keepFullHistory = false,
  onToggleKeepFullHistory,
}: ComposerPrimaryActionsProps) {
  const gt = useGT();
  const m = useMessages();
  const [stopPhase, triggerStop] = useStopPhase({
    threadKey,
    runId,
    canInterrupt,
    canOperateThread,
    isEnvironmentUnavailable,
    isRunning,
    onInterrupt,
    stopRef,
  });
  const pointerFocusProps = preserveComposerFocusOnPointerDown
    ? { onPointerDown: preventPointerFocus }
    : undefined;
  const environmentIdentificationMode = useEnvironmentIdentificationMode();
  const isMac = isMacPlatform(navigator.platform);
  const modifierKey = isMac ? "metaKey" : "ctrlKey";
  const keyboardModifier = useShortcutModifierState()[modifierKey];
  const [pointerModifier, setPointerModifier] = useState<boolean | null>(null);

  // Paste or blur can stale global shortcut state; sync pointer modifier live over Send.
  const syncPointer: PointerEventHandler<HTMLButtonElement> = (event) => {
    const override = event[modifierKey] === keyboardModifier ? null : event[modifierKey];
    if (override !== pointerModifier) setPointerModifier(override);
  };

  const watchModifier = useStableCallback((button: HTMLButtonElement | null) => {
    const view = button?.ownerDocument.defaultView;
    if (!view) return;
    const controller = new AbortController();
    const capture = { capture: true, signal: controller.signal };
    const clear = () => setPointerModifier(null);
    const onKey = (event: KeyboardEvent) => {
      setPointerModifier((current) => (event[modifierKey] === current ? current : null));
    };
    view.addEventListener("keydown", onKey, capture);
    view.addEventListener("keyup", onKey, capture);
    view.addEventListener("paste", clear, capture);
    view.addEventListener("blur", clear, { signal: controller.signal });
    return () => {
      controller.abort();
      clear();
    };
  });
  const isQueuing =
    !isEditingQueuedMessage &&
    resolveComposerDispatchMode({
      running: isRunning,
      activeTurnDefault: followUpBehavior,
      canSteer,
      alternateModifier: pointerModifier ?? keyboardModifier,
    }) === "queue";
  const alternateAction = alternateComposerDispatchAction(followUpBehavior);
  const isSendDisabled = !canOperateThread || sendDisabledReason !== null;
  const stageBackdropVariant = useSidebarStageBackdropVariant(environmentIdentificationMode);

  const renderStopGenerationButton = () => (
    <StopGenerationButton
      key="interrupt"
      stopPhase={stopPhase}
      canOperateThread={canOperateThread}
      stopShortcutLabel={stopShortcutLabel}
      preserveComposerFocusOnPointerDown={preserveComposerFocusOnPointerDown}
      onStopClick={() => triggerStop(onInterrupt, true)}
    />
  );

  // Keep the clicked target at the right edge even if typing changes the primary action.
  const withStopButton = (action: ReactNode) => (
    <>
      {action}
      {stopPhase === "pending" || stopPhase === "timedOut" ? renderStopGenerationButton() : null}
    </>
  );

  if (pendingAction) {
    return (
      <div className={cn("flex items-center justify-end", compact ? "gap-1.5" : "gap-2")}>
        {pendingAction.questionIndex > 0 ? (
          compact ? (
            <Button
              size="icon-sm"
              variant="outline"
              {...pointerFocusProps}
              onClick={onPreviousPendingQuestion}
              disabled={pendingAction.isResponding}
              aria-label={gt("Previous question")}
            >
              <ChevronLeftIcon className="size-3.5" />
            </Button>
          ) : (
            <Button
              size="sm"
              variant="outline"
              {...pointerFocusProps}
              onClick={onPreviousPendingQuestion}
              disabled={pendingAction.isResponding}
            >
              {gt("Previous", { $context: "button that goes to the previous question" })}
            </Button>
          )
        ) : null}
        {children}
        <button
          type="submit"
          className={cn(messageActionPillClassName, "h-8 sm:h-7", compact ? "px-3" : "px-4")}
          {...pointerFocusProps}
          onClick={(event) => {
            if (stopPhase === "landed") event.preventDefault();
          }}
          disabled={
            !canOperateThread ||
            isEnvironmentUnavailable ||
            isSendDisabled ||
            pendingAction.isResponding ||
            (!voiceInputActive &&
              (pendingAction.isLastQuestion
                ? !pendingAction.isComplete
                : !pendingAction.canAdvance))
          }
        >
          {formatPendingPrimaryActionLabel(
            {
              compact,
              isLastQuestion: pendingAction.isLastQuestion,
              isResponding: pendingAction.isResponding,
              questionIndex: pendingAction.questionIndex,
            },
            m,
          )}
        </button>
        {canInterrupt || stopPhase === "pending" || stopPhase === "timedOut"
          ? renderStopGenerationButton()
          : null}
      </div>
    );
  }

  if (
    (canInterrupt || stopPhase === "pending" || stopPhase === "timedOut") &&
    !hasSendableContent &&
    !isEditingQueuedMessage
  ) {
    return (
      <>
        {children}
        {renderStopGenerationButton()}
      </>
    );
  }

  const showResume = canResume && !hasSendableContent && !isEditingQueuedMessage;

  const compactTokens =
    compactBeforeSendTokens !== null && !showResume && !isEditingQueuedMessage
      ? formatContextWindowTokens(compactBeforeSendTokens)
      : null;
  const compactsBeforeSend = compactTokens !== null && !keepFullHistory;

  const submitLabel = showResume
    ? gt("Resume thread")
    : isEditingQueuedMessage
      ? gt("Update queued message")
      : compactsBeforeSend
        ? gt("Compact and send")
        : isQueuing
          ? gt("Queue message")
          : isRunning
            ? gt("Steer message")
            : gt("Submit message");
  const submitStatus = isEnvironmentUnavailable
    ? gt("Environment disconnected")
    : (sendDisabledReason ??
      (isPreparingWorktree
        ? gt("Preparing worktree")
        : isSendBusy
          ? isEditingQueuedMessage
            ? gt("Updating queued message")
            : gt("Submitting message")
          : null));
  const modifier = isMacPlatform(navigator.platform) ? "⌘" : "Ctrl";
  const dispatchTooltip =
    alternateAction === "queue"
      ? alternateShortcutLabel
        ? gt("Click to steer, {modifier}-click or {shortcut} to queue", {
            modifier,
            shortcut: alternateShortcutLabel,
          })
        : gt("Click to steer, {modifier}-click to queue", { modifier })
      : alternateShortcutLabel
        ? gt("Click to queue, {modifier}-click or {shortcut} to steer", {
            modifier,
            shortcut: alternateShortcutLabel,
          })
        : gt("Click to queue, {modifier}-click to steer", { modifier });
  const submitTooltip =
    submitStatus ??
    (compactsBeforeSend
      ? gt("Summarize {tokens} tokens of history, then send", { tokens: compactTokens })
      : isRunning && !isEditingQueuedMessage && canSteer
        ? dispatchTooltip
        : submitLabel);

  const sendButton = (
    <button
      ref={watchModifier}
      type={showResume ? "button" : "submit"}
      className={cn(
        "relative isolate flex size-8 shrink-0 items-center justify-center overflow-hidden rounded-full bg-cta text-cta-fg transition-colors duration-120 enabled:cursor-pointer enabled:hover:bg-cta-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring disabled:pointer-events-none disabled:bg-track disabled:text-text-faint motion-reduce:transition-none [&_svg]:pointer-events-none",
        stageBackdropVariant && "enabled:hover:brightness-110",
      )}
      {...pointerFocusProps}
      onPointerEnter={syncPointer}
      onPointerMove={syncPointer}
      onPointerLeave={() => setPointerModifier(null)}
      onClick={(event) => {
        if (stopPhase === "landed") {
          event.preventDefault();
          return;
        }
        if (showResume) onResume?.();
        else onSubmitMessage?.(event);
      }}
      disabled={
        isSendBusy ||
        isSendDisabled ||
        isEnvironmentUnavailable ||
        (!hasSendableContent && !showResume)
      }
      aria-label={submitStatus ?? submitLabel}
    >
      {stageBackdropVariant ? (
        <span className="pointer-events-none absolute inset-0 -z-10" aria-hidden="true">
          <StageBackdropButtonArt variant={stageBackdropVariant} />
        </span>
      ) : null}
      {isSendBusy ? (
        <Spinner size="sm" aria-hidden="true" />
      ) : showResume ? (
        <PlayIcon className="size-4 fill-current" aria-hidden="true" />
      ) : isEditingQueuedMessage ? (
        <CheckIcon className="size-4" aria-hidden="true" />
      ) : isRunning && isQueuing ? (
        <ListPlusIcon className="size-4" aria-hidden="true" />
      ) : isRunning ? (
        <CornerUpRightIcon className="size-4" aria-hidden="true" />
      ) : (
        <svg width="14" height="14" viewBox="0 0 14 14" fill="none" aria-hidden="true">
          <path
            d="M7 11.5V2.5M7 2.5L3 6.5M7 2.5L11 6.5"
            stroke="currentColor"
            strokeWidth="1.8"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      )}
    </button>
  );

  const submit = (
    <Tooltip key="submit">
      <TooltipTrigger render={<span className="inline-flex" />}>{sendButton}</TooltipTrigger>
      <TooltipPopup>{submitTooltip}</TooltipPopup>
    </Tooltip>
  );
  if (compactTokens === null || hideCompactToggle) {
    return withStopButton(
      <>
        {children}
        {submit}
      </>,
    );
  }

  return withStopButton(
    <div data-chat-composer-compact-send="true" className="flex items-center gap-2">
      <Tooltip>
        <TooltipTrigger
          render={
            <button
              type="button"
              className="flex h-7 shrink-0 cursor-pointer items-center gap-1.5 rounded-full px-2.5 font-medium text-base text-text-secondary tabular-nums outline-none hover:bg-track hover:text-text-primary focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-64 sm:text-sm aria-pressed:bg-track aria-pressed:text-text-primary [&_svg]:pointer-events-none [&_svg]:size-4 [&_svg]:text-text-muted"
              {...pointerFocusProps}
              aria-pressed={!keepFullHistory}
              aria-label={gt("Compact {tokens} tokens of history before sending", {
                tokens: compactTokens,
              })}
              disabled={!canOperateThread}
              onClick={onToggleKeepFullHistory}
            />
          }
        >
          <Minimize2Icon aria-hidden="true" />
          <span className="@max-[480px]/composer-surface:hidden">
            {keepFullHistory
              ? gt("Keep", { $context: "keep full history instead of compacting" })
              : gt("Compact", { $context: "verb, compact history before sending" })}
          </span>
          <span className="text-muted-foreground">{compactTokens}</span>
        </TooltipTrigger>
        <TooltipPopup>
          <div>
            {keepFullHistory
              ? gt("Next send keeps all {tokens} tokens.", { tokens: compactTokens })
              : gt("Next send compacts {tokens} tokens first.", { tokens: compactTokens })}
          </div>
          <div>
            {keepFullHistory ? gt("Click to compact first") : gt("Click to keep full history")}
          </div>
        </TooltipPopup>
      </Tooltip>
      {children}
      {submit}
    </div>,
  );
});
