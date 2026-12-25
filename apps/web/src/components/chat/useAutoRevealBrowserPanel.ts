import { scopedThreadKey } from "@coop-code/client-runtime/environment";
import type { ThreadStructureVisibleTurnItem } from "@coop-code/client-runtime/state/shell";
import { hasSilentOnPassThreadTag, type RunId, type ScopedThreadRef } from "@coop-code/contracts";
import { isBrowserAutoRevealTool } from "@coop-code/shared/mcpToolPrewarm";
import { useEffect, useRef } from "react";

import { selectBrowserPaneDismissedForRun, useRightPanelStore } from "../../rightPanelStore";

const ACTIVE_AUTO_REVEAL_STATUSES: ReadonlySet<string> = new Set(["pending", "running", "waiting"]);
const MAX_TRIGGERED_KEYS = 200;

export interface AutoRevealBrowserToolItem {
  readonly id: string;
  readonly runId: RunId | null;
  readonly type: string;
  readonly status: string;
  readonly toolName?: string | null | undefined;
  readonly input?: unknown;
}

export interface AutoRevealBrowserPanelDecisionInput {
  readonly embedded: boolean;
  readonly threadKey: string | null;
  readonly threadTags?: ReadonlyArray<string> | undefined;
  readonly browserAvailable: boolean;
  readonly canOperatePreview: boolean;
  readonly previewPanelOpen: boolean;
  readonly activeRunId: RunId | null;
  readonly dismissedForRun: boolean;
  readonly activeTabId: string | null;
  readonly turnItems: ReadonlyArray<AutoRevealBrowserToolItem>;
  readonly triggeredKeys: ReadonlySet<string>;
}

export type AutoRevealBrowserPanelDecision =
  | {
      readonly kind: "open-browser";
      readonly tabId: string;
      readonly itemId: string;
      readonly dedupKey: string;
    }
  | {
      readonly kind: "create-browser-surface";
      readonly itemId: string;
      readonly dedupKey: string;
    };

export function resolveAutoRevealBrowserPanelDecision(
  input: AutoRevealBrowserPanelDecisionInput,
): AutoRevealBrowserPanelDecision | null {
  if (input.embedded || input.threadKey === null) return null;
  if (hasSilentOnPassThreadTag(input.threadTags)) return null;
  if (!input.browserAvailable || !input.canOperatePreview) return null;
  if (input.previewPanelOpen) return null;
  if (input.activeRunId === null || input.dismissedForRun) return null;

  for (let index = input.turnItems.length - 1; index >= 0; index -= 1) {
    const item = input.turnItems[index]!;
    if (item.type !== "dynamic_tool") continue;
    if (item.runId !== input.activeRunId) continue;
    if (!ACTIVE_AUTO_REVEAL_STATUSES.has(item.status)) continue;
    if (!isBrowserAutoRevealTool(item.toolName, item.input)) continue;
    const dedupKey = `${input.threadKey}:${input.activeRunId}:${item.id}`;
    if (input.triggeredKeys.has(dedupKey)) continue;
    return input.activeTabId
      ? { kind: "open-browser", tabId: input.activeTabId, itemId: item.id, dedupKey }
      : { kind: "create-browser-surface", itemId: item.id, dedupKey };
  }
  return null;
}

export interface UseAutoRevealBrowserPanelInput {
  readonly embedded: boolean;
  readonly activeThreadRef: ScopedThreadRef | null;
  readonly threadTags?: ReadonlyArray<string> | undefined;
  readonly browserAvailable: boolean;
  readonly canOperatePreview: boolean;
  readonly previewPanelOpen: boolean;
  readonly activeRunId: RunId | null;
  readonly activeTabId: string | null;
  readonly visibleTurnItems: ReadonlyArray<ThreadStructureVisibleTurnItem>;
  readonly createBrowserSurface: () => void;
}

export function useAutoRevealBrowserPanel(input: UseAutoRevealBrowserPanelInput): void {
  const {
    embedded,
    activeThreadRef,
    threadTags,
    browserAvailable,
    canOperatePreview,
    previewPanelOpen,
    activeRunId,
    activeTabId,
    visibleTurnItems,
    createBrowserSurface,
  } = input;
  const dismissedForRun = useRightPanelStore((state) =>
    selectBrowserPaneDismissedForRun(
      state.dismissedBrowserPaneRunIdByThreadKey,
      activeThreadRef,
      activeRunId,
    ),
  );
  const triggeredKeysRef = useRef<Set<string>>(new Set());
  const threadKey = activeThreadRef ? scopedThreadKey(activeThreadRef) : null;

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- opens the right-panel browser surface when an active run invokes a browser tool
  useEffect(() => {
    if (
      embedded ||
      !activeThreadRef ||
      threadKey === null ||
      !browserAvailable ||
      !canOperatePreview ||
      previewPanelOpen ||
      activeRunId === null ||
      dismissedForRun
    ) {
      return;
    }
    const turnItems: ReadonlyArray<AutoRevealBrowserToolItem> = visibleTurnItems.map(
      (row) => row.item,
    );
    const decision = resolveAutoRevealBrowserPanelDecision({
      embedded,
      threadKey,
      threadTags,
      browserAvailable,
      canOperatePreview,
      previewPanelOpen,
      activeRunId,
      dismissedForRun,
      activeTabId,
      turnItems,
      triggeredKeys: triggeredKeysRef.current,
    });
    if (!decision) return;
    if (triggeredKeysRef.current.size >= MAX_TRIGGERED_KEYS) {
      triggeredKeysRef.current.clear();
    }
    triggeredKeysRef.current.add(decision.dedupKey);
    if (decision.kind === "open-browser") {
      useRightPanelStore.getState().openBrowser(activeThreadRef, decision.tabId);
    } else {
      createBrowserSurface();
    }
  }, [
    activeRunId,
    activeTabId,
    activeThreadRef,
    browserAvailable,
    canOperatePreview,
    createBrowserSurface,
    dismissedForRun,
    embedded,
    previewPanelOpen,
    threadKey,
    threadTags,
    visibleTurnItems,
  ]);
}
