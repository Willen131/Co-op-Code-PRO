import { useAtomValue } from "@effect/atom-react";
import {
  AuthOrchestrationOperateScope,
  type EnvironmentId,
  type ScopedThreadRef,
  type ThreadId,
} from "@coop-code/contracts";
import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import type { ChildThreadApproval } from "@coop-code/client-runtime/state/thread-requests";
import { fullAccessOverrideExplanation } from "@coop-code/client-runtime/state/thread-requests";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@coop-code/client-runtime/state/runtime";
import { useNavigate } from "@tanstack/react-router";
import { T, useGT, useMessages, Var } from "gt-react";
import { useRef, useState } from "react";
import { useEnvironmentScope } from "../../state/session";
import { childThreadApprovalsAtom, threadEnvironment } from "../../state/threads";
import { useAtomCommand } from "../../state/use-atom-command";
import { buildThreadRouteParams } from "../../threadRoutes";
import { Button, InlineButton } from "../ui/button";
import { ComposerPendingApprovalActions } from "./ComposerPendingApprovalActions";

const USER_TAKEOVER_ESCALATED_REASON = "User took over approval review";

function ChildApproval({
  entry,
  onOpenThread,
}: {
  entry: ChildThreadApproval;
  onOpenThread?: ((threadId: ThreadId, environmentId?: EnvironmentId) => void) | undefined;
}) {
  const canRespond = useEnvironmentScope(entry.thread.environmentId, AuthOrchestrationOperateScope);
  const respond = useAtomCommand(threadEnvironment.respondToApproval, { reportFailure: false });
  const takeover = useAtomCommand(threadEnvironment.takeoverApprovalReview, {
    reportFailure: false,
  });
  const navigate = useNavigate();
  const gt = useGT();
  const messages = useMessages();
  const [responding, setResponding] = useState(false);
  const [takingOver, setTakingOver] = useState(false);
  const inFlightRef = useRef(false);
  const [error, setError] = useState<string | null>(null);
  const { approval } = entry;
  const openChildThread = () => {
    if (onOpenThread) {
      onOpenThread(entry.thread.threadId, entry.thread.environmentId);
      return;
    }
    void navigate({
      to: "/$environmentId/$threadId",
      params: buildThreadRouteParams(entry.thread),
    });
  };
  const childLink = <InlineButton onClick={openChildThread}>{entry.title}</InlineButton>;
  if (approval.parentReview?.status === "reviewing") {
    return (
      <section
        aria-label={gt("Parent agent reviewing approval for {title}", { title: entry.title })}
        className="rounded-lg border border-hairline bg-subcard px-3 py-2 text-xs"
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p className="min-w-0 text-muted-foreground">
            <T>
              Parent agent is reviewing permission request for <Var>{childLink}</Var>…
            </T>
          </p>
          <Button
            type="button"
            size="touch-multiline"
            variant="outline"
            disabled={!canRespond || takingOver}
            onClick={async () => {
              if (!canRespond || takingOver || inFlightRef.current) return;
              inFlightRef.current = true;
              setTakingOver(true);
              setError(null);
              const result = await takeover({
                environmentId: entry.thread.environmentId,
                input: {
                  threadId: entry.thread.threadId,
                  requestId: approval.requestId,
                },
              }).finally(() => {
                inFlightRef.current = false;
                setTakingOver(false);
              });
              if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
                const failure = squashAtomCommandFailure(result);
                setError(
                  thrownErrorMessage(failure, messages) ??
                    (failure instanceof Error
                      ? failure.message
                      : gt("Failed to take over approval review.")),
                );
              }
            }}
          >
            <T>Take over now</T>
          </Button>
        </div>
        {error !== null ? (
          <p role="alert" className="mt-2 text-destructive">
            {error}
          </p>
        ) : null}
      </section>
    );
  }
  return (
    <section
      aria-label={gt("Approval from {title}", { title: entry.title })}
      className="rounded-lg border border-hairline bg-subcard p-3 text-xs"
    >
      <p className="mb-2 font-medium">
        <T>
          Approval needed from <Var>{childLink}</Var>
        </T>
      </p>
      {approval.parentReview?.status === "escalated" ? (
        <p className="mb-2 text-warning-foreground">
          {approval.parentReview.escalatedReason === USER_TAKEOVER_ESCALATED_REASON ? (
            <T>You took over approval review from the parent agent.</T>
          ) : approval.parentReview.escalatedReason ? (
            <T>
              Escalated by parent agent: <Var>{approval.parentReview.escalatedReason}</Var>
            </T>
          ) : (
            <T>Escalated by parent agent for your review.</T>
          )}
        </p>
      ) : null}
      <pre className="max-h-64 overflow-auto rounded-lg border border-hairline bg-tray px-3 py-2.5 font-mono text-sm whitespace-pre-wrap select-text wrap-anywhere">
        {approval.detail || approval.requestKind}
      </pre>
      {approval.appName ? <p className="mt-2 text-muted-foreground">{approval.appName}</p> : null}
      {approval.responseCapability !== "live" ? (
        <p className="mt-2 text-warning">
          <T>Provider process is gone. Interrupt or restart the child thread to respond.</T>
        </p>
      ) : null}
      {approval.reason ? <p className="mt-2 text-muted-foreground">{approval.reason}</p> : null}
      {approval.fullAccessOverride ? (
        <p className="mt-2 text-muted-foreground">
          {fullAccessOverrideExplanation(approval.fullAccessOverride, messages)}
        </p>
      ) : null}
      <div className="mt-3 flex flex-wrap items-center justify-end gap-2 max-sm:[&_button]:h-auto max-sm:[&_button]:min-h-11 max-sm:[&_button]:min-w-11 max-sm:[&_button]:whitespace-normal max-sm:[&_button]:py-2">
        <ComposerPendingApprovalActions
          threadRef={entry.thread}
          requestId={approval.requestId}
          isResponding={responding}
          canRespond={approval.responseCapability === "live"}
          disabled={!canRespond}
          options={approval.options}
          onModeSwitchError={setError}
          onRespondToApproval={async (requestId, decision) => {
            if (!canRespond || responding || inFlightRef.current) return;
            inFlightRef.current = true;
            setResponding(true);
            setError(null);
            const result = await respond({
              environmentId: entry.thread.environmentId,
              input: { threadId: entry.thread.threadId, requestId, decision },
            }).finally(() => {
              inFlightRef.current = false;
              setResponding(false);
            });
            if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
              const failure = squashAtomCommandFailure(result);
              setError(
                failure instanceof Error
                  ? failure.message
                  : gt("Failed to submit approval decision."),
              );
            }
            return result;
          }}
        />
      </div>
      {error !== null ? (
        <p role="alert" className="mt-2 text-destructive">
          {error}
        </p>
      ) : null}
    </section>
  );
}

export function ChildThreadApprovals({
  threadRef,
  onOpenThread,
}: {
  threadRef: ScopedThreadRef | null;
  onOpenThread?: ((threadId: ThreadId, environmentId?: EnvironmentId) => void) | undefined;
}) {
  const approvals = useAtomValue(childThreadApprovalsAtom(threadRef));
  if (approvals.length === 0) return null;
  return (
    <div
      data-slot="child-thread-approvals"
      className="mb-2 flex max-h-80 flex-col gap-2 overflow-auto"
    >
      {approvals.map((entry) => (
        <ChildApproval
          key={JSON.stringify([
            entry.thread.environmentId,
            entry.thread.threadId,
            entry.approval.requestId,
          ])}
          entry={entry}
          onOpenThread={onOpenThread}
        />
      ))}
    </div>
  );
}
