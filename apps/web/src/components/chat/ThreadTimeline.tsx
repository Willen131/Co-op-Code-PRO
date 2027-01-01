import type { ScopedThreadRef } from "@coop-code/contracts";
import { useGT } from "gt-react";
import {
  type ComponentProps,
  createContext,
  type ReactNode,
  useContext,
  useLayoutEffect,
} from "react";
import { useIncrementalTimelineEntries } from "../../hooks/useIncrementalTimelineEntries";
import type { TimelineEntriesInput, TimelineEntry } from "../../session-logic";
import { useTimelineVisibleTurnItems } from "../../state/entities";
import {
  peekRememberedThreadTimeline,
  rememberReadyThreadTimeline,
  resolveThreadSwitchTimeline,
  timelineHasEphemeralPreviewUrls,
} from "../ChatView.logic";
import { MessagesTimeline } from "./MessagesTimeline";
import { useThreadFindWindow } from "./useThreadFindWindow";

const NO_MESSAGES = [] as const;
const NO_ITEMS = [] as const;

const FooterContext = createContext<ReactNode>(null);

function TimelineFooter() {
  return useContext(FooterContext);
}

// Changes to controls in the footer need not render the message list.
const footerContent = <TimelineFooter />;

/**
 * The timeline with isolated streaming structure. ChatView reads the thread through
 * its quiet atoms; this reads isolatedTimelineVisibleTurnItemsAtom, so streamed
 * assistant and reasoning text deltas bypass both ChatView and the timeline list and
 * reach only their own row via useAssistantMessageText / useReasoningText.
 */
export function ThreadTimeline({
  threadDetailRef,
  entriesInput,
  draftEntries,
  activeThreadKey,
  syncing,
  detailLoading,
  footer,
  ...timelineProps
}: Omit<ComponentProps<typeof MessagesTimeline>, "timelineEntries"> & {
  /** Null until the thread's detail may load; see resolveThreadDetailRef. */
  threadDetailRef: ScopedThreadRef | null;
  entriesInput: Omit<TimelineEntriesInput, "visibleTurnItems">;
  /** A local draft's optimistic rows; null for a server thread. */
  draftEntries: ReadonlyArray<TimelineEntry> | null;
  activeThreadKey: string | null;
  syncing: boolean;
  detailLoading: boolean;
}) {
  const visibleTurnItems = useTimelineVisibleTurnItems(threadDetailRef);
  const serverEntries = useIncrementalTimelineEntries(activeThreadKey, {
    ...entriesInput,
    visibleTurnItems,
  });
  const entries = draftEntries ?? serverEntries;
  const gt = useGT();
  const search = useThreadFindWindow(threadDetailRef, entries, timelineProps.historyControls);
  const searchEntries = useIncrementalTimelineEntries(activeThreadKey, {
    ...entriesInput,
    optimisticMessages: NO_MESSAGES,
    anchoredMessages: NO_MESSAGES,
    visibleTurnItems: search.page?.items ?? NO_ITEMS,
  });
  const displayedEntries = resolveThreadSwitchTimeline({
    loading: entries.length === 0 && syncing,
    activeThreadKey,
    nextEntries: entries,
    rememberedForActive: peekRememberedThreadTimeline<typeof entries>(activeThreadKey),
  });
  useLayoutEffect(() => {
    if (detailLoading || entries.length === 0 || timelineHasEphemeralPreviewUrls(entries)) {
      return;
    }
    rememberReadyThreadTimeline({ threadKey: activeThreadKey, entries });
  }, [activeThreadKey, detailLoading, entries]);
  return (
    <FooterContext
      value={
        search.page ? (
          search.page.newerCursor ? (
            <button
              type="button"
              data-slot="find-newer"
              className="min-h-11 w-full text-xs text-muted-foreground hover:text-foreground"
              aria-disabled={search.history?.loading}
              onMouseDown={(event) => event.preventDefault()}
              onClick={search.loadNewer}
            >
              {gt("Load newer turns")}
            </button>
          ) : null
        ) : (
          footer
        )
      }
    >
      <MessagesTimeline
        {...timelineProps}
        historyControls={search.history}
        syncing={syncing}
        timelineEntries={search.page ? searchEntries : displayedEntries}
        footer={footer == null && !search.page ? null : footerContent}
      />
    </FooterContext>
  );
}
