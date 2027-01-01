import { useMessages } from "gt-react";
import { CheckIcon, CopyIcon } from "lucide-react";
import { useState } from "react";

import { useCopyToClipboard } from "~/hooks/useCopyToClipboard";

import { Button } from "../ui/button";
import { ActivityInnerWell } from "./ActivityPrimitives";
import "./claudeToolCards.css";
import { computeLongOutputSlice } from "./nativeChildWork.logic";
import { formatNativeChildShowAll, nativeChildWorkLabel } from "./nativeChildWorkMessages";

export function NativeChildWorkOutputBlock(props: {
  readonly text: string;
  readonly truncated?: boolean | undefined;
}) {
  const messages = useMessages();
  const [showAll, setShowAll] = useState(false);
  const { copyToClipboard, isCopied } = useCopyToClipboard({ timeout: 1500 });
  const slice = computeLongOutputSlice(props.text);
  const visibleText = slice.isLong && !showAll ? slice.previewText : props.text;
  const copyLabel = isCopied
    ? nativeChildWorkLabel(messages, "copied")
    : nativeChildWorkLabel(messages, "copyOutput");

  return (
    <div className="mt-2 space-y-1.5">
      <div className="flex items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-1.5">
          <span className="text-2xs font-medium text-muted-foreground">
            {nativeChildWorkLabel(messages, "output")}
          </span>
          {props.truncated ? (
            <span
              data-claude-badge
              className="inline-flex items-center rounded px-1.5 py-0.5 text-2xs leading-tight"
            >
              {nativeChildWorkLabel(messages, "outputTruncated")}
            </span>
          ) : null}
        </div>
        <button
          type="button"
          data-claude-action
          aria-label={copyLabel}
          onClick={() => copyToClipboard(props.text, undefined)}
          onKeyDown={(event) => event.stopPropagation()}
          className="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 font-sans text-2xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        >
          {isCopied ? (
            <CheckIcon aria-hidden className="size-3 shrink-0" />
          ) : (
            <CopyIcon aria-hidden className="size-3 shrink-0" />
          )}
          <span>{copyLabel}</span>
        </button>
      </div>
      <ActivityInnerWell className="max-h-72 overflow-auto">
        <pre
          data-claude-well-code
          className="m-0 whitespace-pre-wrap break-words font-mono text-xs"
        >
          {visibleText}
        </pre>
      </ActivityInnerWell>
      {slice.isLong ? (
        <div className="flex justify-start">
          <Button size="xs" variant="ghost" onClick={() => setShowAll((prev) => !prev)}>
            {showAll
              ? nativeChildWorkLabel(messages, "showLess")
              : formatNativeChildShowAll(messages, slice.totalLines)}
          </Button>
        </div>
      ) : null}
    </div>
  );
}
