import { useId, useState } from "react";
import { T, useGT } from "gt-react";
import { ChevronDownIcon, ChevronUpIcon } from "lucide-react";
import { findRevealRef } from "./markdownFindContext";

export function AsyncAnswerHeader(props: {
  readonly questions: readonly string[];
  readonly queued?: boolean;
  readonly waiting?: boolean;
  readonly findActive?: boolean;
}) {
  const gt = useGT();
  const id = useId();
  const [expanded, setExpanded] = useState(false);
  const question = props.questions.join("\n\n");
  const preview = question.replace(/\s+/g, " ").trim();
  const summary = preview.length > 64 ? preview.slice(0, 63).trimEnd() + "\u2026" : preview;
  return (
    <div className="mb-1 flex min-w-0 flex-col gap-1 text-xs text-muted-foreground">
      <span className="font-medium">
        {props.waiting ? (
          <T>Answer queued until the current turn ends</T>
        ) : props.queued ? (
          <T>Queued answer</T>
        ) : (
          <T>Your answer</T>
        )}
      </span>
      {question ? (
        <>
          <button
            type="button"
            aria-label={expanded ? gt("Hide question") : gt("Show question")}
            aria-expanded={expanded}
            aria-controls={id}
            className="flex min-w-0 cursor-pointer items-center gap-1 text-start hover:text-foreground"
            onClick={() => setExpanded(!expanded)}
          >
            {expanded ? (
              <ChevronUpIcon className="size-3 shrink-0" />
            ) : (
              <ChevronDownIcon className="size-3 shrink-0" />
            )}
            <span className="truncate">{expanded ? gt("Hide question") : summary}</span>
          </button>
          <div
            id={id}
            hidden={!expanded}
            data-thread-find-text={props.queued ? undefined : "true"}
            ref={findRevealRef(() => setExpanded(true))}
            className="whitespace-pre-wrap wrap-anywhere"
          >
            {expanded || props.findActive ? question : null}
          </div>
        </>
      ) : null}
    </div>
  );
}
