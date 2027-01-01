import type { EnvironmentId, ThreadId } from "@coop-code/contracts";
import { useGT } from "gt-react";
import { useState } from "react";
import { threadEnvironment } from "../../state/threads";
import { useAtomCommand } from "../../state/use-atom-command";

export interface TaskProgressDeferredWork {
  readonly threadId: ThreadId;
  readonly anchors: readonly { readonly id: string; readonly cursor: string }[];
}

export function useTaskProgressWorkHistory(
  environmentId: EnvironmentId,
  work: TaskProgressDeferredWork | null | undefined,
) {
  const gt = useGT();
  const loadHistory = useAtomCommand(threadEnvironment.loadEarlierHistory, {
    reportFailure: false,
  });
  const [status, setStatus] = useState<"idle" | "loading" | "failed">("idle");
  const anchor = work?.anchors.at(-1);
  const load = async () => {
    if (!work || !anchor || status === "loading") return;
    setStatus("loading");
    const result = await loadHistory({
      environmentId,
      input: { threadId: work.threadId, workAnchorId: anchor.id, workPageCursor: anchor.cursor },
    });
    setStatus(result._tag === "Failure" || result.value._tag === "error" ? "failed" : "idle");
  };
  return {
    load,
    loading: anchor !== undefined && status === "loading",
    error: anchor && status === "failed" ? gt("Couldn't load work. Click to retry.") : null,
  };
}
