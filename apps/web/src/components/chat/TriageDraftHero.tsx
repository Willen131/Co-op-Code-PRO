import { msg, T, Var } from "gt-react";
import { useCopyToClipboard } from "~/hooks/useCopyToClipboard";
import { TRIAGE_CLI_COMMAND } from "~/hooks/useStartTriage";

import { InlineButton } from "../ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

/**
 * The empty-draft hero for a triage session, in place of "What should we work on?".
 * Keeps the regular hero's heading-plus-one-line rhythm above the composer.
 */
export function TriageDraftHero(props: {
  readonly machineLabel: string | null;
  readonly serverVersion: string | null;
}) {
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    timeout: 1500,
    target: {
      target: "command",
      unavailableMessage: msg("Clipboard API is unavailable while copying command."),
      failureMessage: msg("Failed to copy command to the clipboard."),
    },
  });
  return (
    <div className="mx-auto flex w-full max-w-(--chat-content-max-width) flex-col items-center text-center">
      <h1 className="w-full text-center text-2xl leading-tight sm:text-3xl font-semibold tracking-tight text-balance text-text-primary">
        <T>What went wrong?</T>
      </h1>
      <p className="mt-3 inline-flex max-w-full flex-wrap items-center justify-center gap-1.5 rounded-full border border-hairline bg-subcard px-3.5 py-1 text-xs text-text-secondary">
        <Tooltip>
          <TooltipTrigger
            render={
              <span tabIndex={0} className="min-w-0 truncate font-medium text-text-primary" />
            }
          >
            {props.machineLabel ?? <T>This machine</T>}
            {props.serverVersion === null ? null : (
              <span className="ml-1.5 font-normal text-text-muted">v{props.serverVersion}</span>
            )}
          </TooltipTrigger>
          <TooltipPopup side="bottom">
            <T>
              The agent reads Co-op Code's logs and source here, and asks before it applies a fix or
              posts anything.
            </T>
          </TooltipPopup>
        </Tooltip>
        <span aria-hidden className="h-3.5 w-px shrink-0 bg-hairline" />
        <Tooltip>
          <TooltipTrigger
            render={
              <InlineButton
                tone="muted"
                className="pointer-events-auto"
                onClick={() => copyToClipboard(TRIAGE_CLI_COMMAND, undefined)}
              />
            }
          >
            {isCopied ? (
              <T>Copied</T>
            ) : (
              <T>
                or run
                <code className="ml-1 font-mono text-xs">
                  <Var>{TRIAGE_CLI_COMMAND}</Var>
                </code>
              </T>
            )}
          </TooltipTrigger>
          <TooltipPopup side="bottom">
            <T>Copy command, for a terminal</T>
          </TooltipPopup>
        </Tooltip>
      </p>
    </div>
  );
}
