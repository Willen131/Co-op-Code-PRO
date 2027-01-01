import type { OrchestrationV2ThreadHistoryPage, ScopedThreadRef } from "@coop-code/contracts";
import { useContext, useEffect, useEffectEvent, useState } from "react";
import { threadEnvironment } from "../../state/threads";
import { useAtomCommand } from "../../state/use-atom-command";
import type { TimelineEntry } from "../../session-logic";
import { createTimelineEntryLookup } from "./timelineJumpIndex";
import type { MessagesTimelineHistoryControls } from "./MessagesTimeline";
import { ThreadFindTimelineContext } from "./ThreadFindProvider";

type Page = OrchestrationV2ThreadHistoryPage;

function joinFindPages(current: Page, page: Page, forward: boolean): Page {
  const seen = new Set(
    current.items.map((row) => JSON.stringify([row.sourceThreadId, row.sourceItemId])),
  );
  const added = page.items.filter(
    (row) => !seen.has(JSON.stringify([row.sourceThreadId, row.sourceItemId])),
  );
  return forward
    ? {
        ...current,
        items: [...current.items, ...added],
        newerCursor: added.length ? (page.newerCursor ?? null) : null,
      }
    : {
        ...current,
        items: [...added, ...current.items],
        nextCursor: added.length ? page.nextCursor : null,
        hasMoreHistory: added.length > 0 && page.hasMoreHistory,
      };
}

// Leave the contiguous, live tail intact. A search selection owns only the
// pages the user opened around it, and drops them when find closes.
export function useThreadFindWindow(
  thread: ScopedThreadRef | null,
  entries: readonly TimelineEntry[],
  controls: MessagesTimelineHistoryControls | undefined,
) {
  const find = useContext(ThreadFindTimelineContext);
  const match = find?.findOpen ? find.activeFindMatch?.entryId : undefined;
  const target =
    thread && controls?.hasMoreHistory && match && !createTimelineEntryLookup(entries).byId(match)
      ? match
      : null;
  const key =
    target && thread ? JSON.stringify([thread.environmentId, thread.threadId, target]) : null;
  const load = useAtomCommand(threadEnvironment.loadEarlierHistory, { reportFailure: false });
  const [state, setState] = useState<{
    key: string | null;
    page: Page | null;
    loading: boolean;
    error: string | null;
  }>({ key: null, page: null, loading: false, error: null });
  if (state.key !== key) setState({ key, page: null, loading: key !== null, error: null });
  const request = (forward: boolean, signal?: AbortSignal) => {
    if (!thread || !target || !key) return;
    const page = state.page;
    const cursor = forward ? page?.newerCursor : page?.nextCursor;
    if (page && (!cursor || state.loading)) return;
    void load(
      {
        environmentId: thread.environmentId,
        input: {
          threadId: thread.threadId,
          ...(page ? {} : { throughEntryId: target }),
          searchWindow: { view: forward ? "newer" : "focus", ...(cursor ? { cursor } : {}) },
        },
      },
      signal ? { signal } : undefined,
    ).then((result) => {
      if (signal?.aborted) return;
      const value = result._tag === "Success" ? result.value : null;
      const next = value?._tag === "loaded" ? value.window : undefined;
      setState((current) => {
        if (current.key !== key || current.page !== page) return current;
        // Servers without search windows continue to use the regular history loader.
        if (!next || (!page && next.items.length === 0)) {
          return {
            ...current,
            loading: false,
            error: value?._tag === "error" ? value.message : null,
          };
        }
        return {
          key,
          page: page ? joinFindPages(page, next, forward) : next,
          loading: false,
          error: null,
        };
      });
    });
  };
  const open = useEffectEvent((signal: AbortSignal) => request(false, signal));
  useEffect(() => {
    if (!key) return;
    const abort = new AbortController();
    open(abort.signal);
    return () => abort.abort();
  }, [key]);

  const active = key && key === state.key ? state.page : null;
  const extend = (forward: boolean) => {
    if (state.loading || !(forward ? active?.newerCursor : active?.nextCursor)) return;
    setState({ ...state, loading: true, error: null });
    request(forward);
  };
  const history: MessagesTimelineHistoryControls | undefined =
    key && (active || state.loading || state.key !== key)
      ? {
          loading: state.loading || state.key !== key,
          error: state.error,
          hasMoreHistory: active?.hasMoreHistory ?? true,
          onLoadEarlier: () => extend(false),
        }
      : controls;
  return { page: active, history, loadNewer: () => extend(true) };
}
