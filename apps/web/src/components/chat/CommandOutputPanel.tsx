import type { CommandOutputView } from "@coop-code/client-runtime/state/command-output";
import type { EnvironmentId, ThreadId, TurnItemId } from "@coop-code/contracts";
import { TERMINAL_PALETTES, terminalOutputSpans } from "@coop-code/shared/terminalOutput";
import { T, Var } from "gt-react";
import { useLayoutEffect, useRef } from "react";

import { useTheme } from "../../hooks/useTheme";
import { useServerConfigs } from "../../state/entities";
import { orchestrationEnvironment } from "../../state/orchestration";
import { useEnvironmentQuery } from "../../state/query";
import "./claudeToolCards.css";
import { parseCleanStdout } from "./commandDisplay.logic";
import { useInitialOutputReady, type TurnItemSource } from "./timelineRowContext";

const FOLLOW_SLACK_PX = 8;

export function useCommandOutputStreaming(environmentId: EnvironmentId): boolean {
  return (
    useServerConfigs().get(environmentId)?.environment.capabilities.commandOutputStreaming === true
  );
}

export function CommandOutputPanel(props: {
  readonly onInitialOutputReady?: (() => void) | undefined;
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  readonly itemId: TurnItemId;
  readonly source?: TurnItemSource["commandOutput"] | undefined;
  readonly failed?: boolean | undefined;
}) {
  const input = { threadId: props.threadId, itemId: props.itemId };
  const { data, error } = useEnvironmentQuery<CommandOutputView, unknown>(
    props.source
      ? props.source(input)
      : orchestrationEnvironment.v2.commandOutput({ environmentId: props.environmentId, input }),
  );
  useInitialOutputReady(data === null && !error, props.onInitialOutputReady);
  const scrollRef = useRef<HTMLDivElement>(null);
  const followRef = useRef(true);
  const text = data?.output.text ?? "";
  const { resolvedTheme } = useTheme();

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- pins the output scroller's scrollTop to the bottom after each commit while the user follows
  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (element && followRef.current) element.scrollTop = element.scrollHeight;
  });

  if (text.length === 0) {
    if (error) {
      return (
        <div className="text-xs" style={{ color: "var(--cmd-stderr-text)" }}>
          <T>
            Couldn&apos;t load output: <Var>{error}</Var>
          </T>
        </div>
      );
    }
    if (data === null) {
      return (
        <div className="text-xs italic" style={{ color: "var(--cmd-footer-text)" }}>
          <T>Loading output…</T>
        </div>
      );
    }
    return data.running ? null : (
      <div className="text-xs italic" style={{ color: "var(--cmd-footer-text)" }}>
        <T>No output.</T>
      </div>
    );
  }

  const hasAnsi = text.includes("\u001b");
  const parsed = hasAnsi ? null : parseCleanStdout(text);
  const spans = hasAnsi ? terminalOutputSpans(text, TERMINAL_PALETTES[resolvedTheme]) : [];

  return (
    <div
      ref={scrollRef}
      data-claude-stdout
      onScroll={(event) => {
        const element = event.currentTarget;
        followRef.current =
          element.scrollHeight - element.scrollTop - element.clientHeight <= FOLLOW_SLACK_PX;
      }}
      className="space-y-1.5 overflow-y-auto"
      style={props.failed ? { color: "var(--cmd-stderr-text)" } : undefined}
    >
      {data?.output.truncated ? (
        <div className="italic" style={{ color: "var(--cmd-footer-text)" }}>
          <T>Earlier output not shown</T>
        </div>
      ) : null}
      {parsed ? (
        <>
          {parsed.alignedRows.length > 0 ? (
            <div className="space-y-0.5">
              {parsed.alignedRows.map((row, index) => (
                // oxlint-disable-next-line react/no-array-index-key -- stdout rows append in order
                <div key={index} className="flex items-baseline justify-between gap-4">
                  <code data-claude-mono className="min-w-0 break-all">
                    {row.path}
                  </code>
                  <code
                    data-claude-mono
                    className="shrink-0 tabular-nums"
                    style={{ color: "var(--cmd-footer-text)" }}
                  >
                    {`${row.rawBytes.toLocaleString("en-US")} B (${row.humanSize})`}
                  </code>
                </div>
              ))}
            </div>
          ) : null}
          {parsed.restText.length > 0 ? (
            <pre data-claude-mono className="m-0 whitespace-pre-wrap break-words">
              {parsed.restText}
            </pre>
          ) : null}
          {parsed.footerTimestamp ? (
            <div className="pt-0.5 text-2xs" style={{ color: "var(--cmd-footer-text)" }}>
              {parsed.footerTimestamp}
            </div>
          ) : null}
        </>
      ) : (
        <pre data-claude-mono className="m-0 whitespace-pre-wrap break-words">
          {spans.map((span, index) =>
            span.style === null ? (
              span.text
            ) : (
              // oxlint-disable-next-line react/no-array-index-key -- spans rebuild in stream order
              <span key={index} style={span.style}>
                {span.text}
              </span>
            ),
          )}
        </pre>
      )}
    </div>
  );
}
