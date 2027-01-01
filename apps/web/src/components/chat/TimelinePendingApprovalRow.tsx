import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@coop-code/client-runtime/state/runtime";
import {
  FULL_ACCESS_OVERRIDE_QUESTION,
  fullAccessOverrideExplanation,
} from "@coop-code/client-runtime/state/thread-requests";
import { msg, T, useGT, useMessages, Var } from "gt-react";
import { memo, use, useRef, useState } from "react";
import { type PendingApproval } from "../../session-logic";
import { threadEnvironment } from "../../state/threads";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button, InlineButton } from "../ui/button";
import { Kbd } from "../ui/kbd";
import { Popover, PopoverPopup, PopoverTrigger } from "../ui/popover";
import { ComposerPendingApprovalActions } from "./ComposerPendingApprovalActions";
import { MessageCopyButton } from "./MessageCopyButton";
import { ToolActivityIconView, type WorkEntryIconName } from "./TimelineToolActivityIcon";
import { TimelineRowCtx } from "./timelineRowContext";

const USER_TAKEOVER_ESCALATED_REASON = "User took over approval review";

const APPROVAL_PRESENTATION = {
  command: {
    icon: "terminal",
    label: msg("Command approval"),
    heading: msg("Confirm before running"),
    detailLabel: msg("Command", { $context: "noun, shell command awaiting approval" }),
  },
  "file-change": {
    icon: "square-pen",
    label: msg("File change approval"),
    detailLabel: msg("File change"),
  },
  "file-read": { icon: "eye", label: msg("File read approval"), detailLabel: msg("File to read") },
  permission: {
    icon: "wrench",
    label: msg("App permission approval"),
    detailLabel: msg("Permission request"),
  },
  "mcp-elicitation": {
    icon: "hammer",
    label: msg("App access approval"),
    detailLabel: msg("App access request"),
  },
} satisfies Record<
  PendingApproval["requestKind"],
  { icon: WorkEntryIconName; label: string; heading?: string; detailLabel: string }
>;

export const TimelinePendingApprovalRow = memo(function TimelinePendingApprovalRow({
  approval,
}: {
  approval: PendingApproval;
}) {
  const { threadRef, respondingRequestIds, canOperateThread, onRespondToApproval, markdownCwd } =
    use(TimelineRowCtx);
  const gt = useGT();
  const m = useMessages();
  const takeover = useAtomCommand(threadEnvironment.takeoverApprovalReview, {
    reportFailure: false,
  });
  const [takingOver, setTakingOver] = useState(false);
  const [takeoverError, setTakeoverError] = useState<string | null>(null);
  const takeoverInFlightRef = useRef(false);
  const parentReview = approval.parentReview;
  const parentReviewing = parentReview?.status === "reviewing";
  const presentation = APPROVAL_PRESENTATION[approval.requestKind];
  const canRespond = approval.responseCapability === "live";
  const isResponding = respondingRequestIds.includes(approval.requestId);
  const canUseShortcuts =
    canRespond && !parentReviewing && canOperateThread && !isResponding && !!onRespondToApproval;
  const handleTakeover = async () => {
    if (!threadRef || !canOperateThread || takingOver || takeoverInFlightRef.current) return;
    takeoverInFlightRef.current = true;
    setTakingOver(true);
    setTakeoverError(null);
    const result = await takeover({
      environmentId: threadRef.environmentId,
      input: {
        threadId: threadRef.threadId,
        requestId: approval.requestId,
      },
    }).finally(() => {
      takeoverInFlightRef.current = false;
      setTakingOver(false);
    });
    if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
      const failure = squashAtomCommandFailure(result);
      setTakeoverError(
        thrownErrorMessage(failure, m) ??
          (failure instanceof Error ? failure.message : gt("Failed to take over approval review.")),
      );
    }
  };
  const canAccept = approval.options?.some(({ decision }) => decision === "accept") ?? true;
  const canDecline = approval.options?.some(({ decision }) => decision === "decline") ?? true;
  const hasShortcuts = canUseShortcuts && (canAccept || canDecline);
  const detail = approval.detail || m(presentation.label);
  const shell =
    approval.requestKind === "command"
      ? /^(powershell|pwsh|cmd|bash|zsh|fish|sh)(?:\.exe)?(?=\s|$)/i.exec(detail)?.[1]
      : undefined;
  const workspace = approval.requestKind === "command" ? markdownCwd : undefined;
  const commandContext = [
    shell && /^(pwsh|powershell)$/i.test(shell) ? "PowerShell" : shell,
    workspace,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <section
      role="group"
      aria-label={m(presentation.label)}
      data-v2-item-type="approval_request"
      tabIndex={hasShortcuts ? 0 : undefined}
      onKeyDown={(event) => {
        if (
          !hasShortcuts ||
          !onRespondToApproval ||
          event.target !== event.currentTarget ||
          event.defaultPrevented ||
          event.nativeEvent.isComposing ||
          event.keyCode === 229 ||
          event.repeat ||
          event.altKey ||
          event.ctrlKey ||
          event.metaKey ||
          event.shiftKey
        )
          return;
        const decision =
          event.key === "Enter" && canAccept
            ? "accept"
            : event.key === "Escape" && canDecline
              ? "decline"
              : null;
        if (decision === null) return;
        event.preventDefault();
        event.stopPropagation();
        void onRespondToApproval(approval.requestId, decision);
      }}
      className="my-2 grid w-full min-w-0 gap-3 rounded-xl border border-hairline bg-card p-4 text-card-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-none"
    >
      <header className="flex min-w-0 flex-wrap items-start gap-2.5">
        <span className="grid size-7 shrink-0 place-items-center rounded-lg bg-muted text-muted-foreground">
          <ToolActivityIconView
            icon={undefined}
            fallbackName={presentation.icon}
            className="size-4"
            muted
          />
        </span>
        <div className="grid min-w-0 flex-1 gap-0.5 pt-0.5">
          <h3 className="text-sm font-semibold">
            {m("heading" in presentation ? presentation.heading : presentation.label)}
          </h3>
          {approval.appName || commandContext ? (
            <p className="min-w-0 font-mono text-xs text-muted-foreground wrap-anywhere">
              {approval.appName ?? commandContext}
            </p>
          ) : null}
        </div>
        {canRespond && (
          <span
            className={
              parentReviewing
                ? "inline-flex shrink-0 items-center gap-1.5 pt-1 text-xs text-info-foreground"
                : "inline-flex shrink-0 items-center gap-1.5 pt-1 text-xs text-warning-foreground"
            }
          >
            <span aria-hidden className="size-1.5 rounded-full bg-current opacity-60" />
            {parentReviewing ? <T>Parent agent reviewing</T> : <T>Waiting for approval</T>}
          </span>
        )}
      </header>
      {parentReviewing ? (
        <div
          data-approval-parent-review="reviewing"
          className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-hairline bg-subcard px-3 py-2 text-xs"
        >
          <p className="min-w-0 text-muted-foreground">
            <T>Parent agent is reviewing this permission request…</T>
          </p>
          {threadRef ? (
            <Button
              type="button"
              size="xs"
              variant="outline"
              disabled={!canOperateThread || takingOver}
              onClick={() => void handleTakeover()}
            >
              <T>Take over now</T>
            </Button>
          ) : null}
        </div>
      ) : parentReview?.status === "escalated" ? (
        <p data-approval-parent-review="escalated" className="text-xs text-warning-foreground">
          {parentReview.escalatedReason === USER_TAKEOVER_ESCALATED_REASON ? (
            <T>You took over approval review from the parent agent.</T>
          ) : parentReview.escalatedReason ? (
            <T>
              Escalated by parent agent: <Var>{parentReview.escalatedReason}</Var>
            </T>
          ) : (
            <T>Escalated by parent agent for your review.</T>
          )}
        </p>
      ) : null}
      {takeoverError !== null ? (
        <p role="alert" className="text-xs text-destructive">
          {takeoverError}
        </p>
      ) : null}
      {approval.reason && (
        <p className="text-sm leading-relaxed text-muted-foreground select-text wrap-anywhere">
          {approval.reason}
        </p>
      )}
      <div className="relative min-w-0 rounded-lg border border-hairline bg-subcard">
        <code
          aria-label={m(presentation.detailLabel)}
          data-approval-detail="complete"
          tabIndex={0}
          className="block max-h-64 overflow-auto rounded-lg px-3 py-3 pe-11 font-mono text-sm leading-relaxed whitespace-pre-wrap select-text! wrap-anywhere focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
        >
          {shell ? (
            <>
              <span className="font-semibold">{shell}</span>
              {detail.slice(shell.length)}
            </>
          ) : (
            detail
          )}
        </code>
        {approval.detail && (
          <div className="absolute end-2 top-2">
            <MessageCopyButton
              text={approval.detail}
              label={gt("Copy")}
              variant="ghost"
              size="icon-xs"
            />
          </div>
        )}
      </div>
      <footer className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 flex-wrap items-center gap-2 text-xs">
          {!canRespond && (
            <span className="rounded-md bg-destructive/10 px-2 py-1 text-destructive-foreground">
              <T>Provider process is gone. Interrupt or restart the run to respond.</T>
            </span>
          )}
          {hasShortcuts && (
            <div className="flex flex-wrap gap-3 text-muted-foreground">
              {canAccept && (
                <span>
                  <Kbd variant="outline">Enter</Kbd> {gt("Allow once")}
                </span>
              )}
              {canDecline && (
                <span>
                  <Kbd variant="outline">Esc</Kbd>{" "}
                  {gt("Decline", { $context: "verb, response to an approval request" })}
                </span>
              )}
            </div>
          )}
          {approval.fullAccessOverride ? (
            <Popover>
              <PopoverTrigger openOnHover render={<InlineButton tone="muted" />}>
                {m(FULL_ACCESS_OVERRIDE_QUESTION)}
              </PopoverTrigger>
              <PopoverPopup
                aria-label={m(FULL_ACCESS_OVERRIDE_QUESTION)}
                tooltipStyle
                side="top"
                className="max-w-[min(22rem,calc(100vw-2rem))] whitespace-normal"
              >
                {fullAccessOverrideExplanation(approval.fullAccessOverride, m)}
              </PopoverPopup>
            </Popover>
          ) : null}
        </div>
        {canRespond && !parentReviewing && onRespondToApproval && (
          <div className="ms-auto flex max-w-full flex-wrap items-center justify-end gap-3">
            <ComposerPendingApprovalActions
              threadRef={threadRef}
              requestId={approval.requestId}
              disabled={!canOperateThread}
              isResponding={isResponding}
              canRespond={canRespond}
              options={approval.options}
              onRespondToApproval={onRespondToApproval}
            />
          </div>
        )}
      </footer>
    </section>
  );
});
