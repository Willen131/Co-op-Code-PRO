import type { ScopedThreadRef } from "@coop-code/contracts";
import { createStore } from "zustand";
import type { ThreadPanelPresentation } from "../../rightPanelLayout";
import type { DetailsCardMeasurement } from "./ChatCanvasContext";
import { resolveChatCanvasLayout, type ChatCanvasPreview } from "./chatCanvasLayout";
import { resolveThreadDetailsCardLayout } from "./threadDetailsCardLayout";

interface CanvasEdges {
  readonly left: number;
  readonly right: number;
  readonly bottom: number;
}

export interface ChatCanvasMeasurements {
  readonly width: number;
  readonly narrowestWidth?: number;
  readonly detailsWidth?: number;
  readonly height: number;
  readonly padding: number;
  readonly maxChatWidth: number;
  readonly minChatWidth: number;
  readonly composerHeight: number;
  readonly timelineGutter: number;
  /** The find bar's box in canvas coordinates while it is shown. */
  readonly findBar: CanvasEdges | null;
}

interface ChatCanvasStoreState {
  readonly measurements: ChatCanvasMeasurements;
  readonly detailsCardMeasurement: DetailsCardMeasurement | null;
  readonly setMeasurements: (next: ChatCanvasMeasurements) => void;
  readonly measureDetailsCard: (next: DetailsCardMeasurement) => void;
}

const INITIAL_MEASUREMENTS: ChatCanvasMeasurements = {
  width: 0,
  height: 0,
  padding: 48,
  maxChatWidth: 768,
  minChatWidth: 420,
  composerHeight: 0,
  timelineGutter: 0,
  findBar: null,
};

const sameEdges = (a: CanvasEdges | null, b: CanvasEdges | null) =>
  a === b ||
  (a !== null && b !== null && a.left === b.left && a.right === b.right && a.bottom === b.bottom);

const sameMeasurements = (a: ChatCanvasMeasurements, b: ChatCanvasMeasurements) =>
  a.width === b.width &&
  a.detailsWidth === b.detailsWidth &&
  a.narrowestWidth === b.narrowestWidth &&
  a.height === b.height &&
  a.padding === b.padding &&
  a.maxChatWidth === b.maxChatWidth &&
  a.minChatWidth === b.minChatWidth &&
  a.composerHeight === b.composerHeight &&
  a.timelineGutter === b.timelineGutter &&
  sameEdges(a.findBar, b.findBar);

/**
 * One store per chat view: the canvas measures into it, and the chat view's
 * header controls derive the details card presentation from the same inputs.
 */
export const createChatCanvasStore = () =>
  createStore<ChatCanvasStoreState>()((set) => ({
    measurements: INITIAL_MEASUREMENTS,
    detailsCardMeasurement: null,
    setMeasurements: (next) =>
      set((state) => (sameMeasurements(state.measurements, next) ? state : { measurements: next })),
    measureDetailsCard: (next) =>
      set((state) => {
        const current = state.detailsCardMeasurement;
        return current?.threadRef.environmentId === next.threadRef.environmentId &&
          current.threadRef.threadId === next.threadRef.threadId &&
          current.width === next.width &&
          current.fullContentHeight === next.fullContentHeight
          ? state
          : { detailsCardMeasurement: next };
      }),
  }));

export type ChatCanvasStore = ReturnType<typeof createChatCanvasStore>;

const TIMELINE_DETAILS_HANDLE_CLEARANCE = 4;

export function resolveChatCanvasModel({
  measurements,
  preview,
  detailsCardInlineOpen,
  detailsCardEnabled = true,
}: {
  measurements: ChatCanvasMeasurements;
  detailsCardMeasurement: DetailsCardMeasurement | null;
  /** The thread whose details card sits on the canvas; other threads' measurements are stale. */
  threadRef: ScopedThreadRef | null;
  preview: ChatCanvasPreview | null;
  detailsCardInlineOpen: boolean;
  detailsCardEnabled?: boolean;
}) {
  const container = { width: measurements.width, height: measurements.height };
  const { findBar } = measurements;
  const detailsCardTopInset = findBar?.bottom ?? 0;
  const lane = { padding: measurements.padding, minChatWidth: measurements.minChatWidth };
  const effectiveDetailsCardInlineOpen = detailsCardEnabled && detailsCardInlineOpen;
  // The preview avoids where an open inline card would sit, whether or not a
  // preview overlap has pushed the card itself into popover mode.
  const preferredDetailsCard = resolveThreadDetailsCardLayout({
    container,
    narrowestWidth: measurements.narrowestWidth ?? measurements.width,
    requestedWidth: measurements.detailsWidth ?? container.width / 5,
    lane,
    frame: null,
    topInset: detailsCardTopInset,
  });
  const detailsCard =
    effectiveDetailsCardInlineOpen && preferredDetailsCard
      ? {
          left: preferredDetailsCard.x,
          right: preferredDetailsCard.x + preferredDetailsCard.width,
          bottom: preferredDetailsCard.y + preferredDetailsCard.height,
        }
      : null;
  const layout = resolveChatCanvasLayout({
    container,
    preview,
    padding: measurements.padding,
    maxChatWidth: measurements.maxChatWidth,
    minChatWidth: measurements.minChatWidth,
    composerHeight: measurements.composerHeight,
    detailsCard,
    findBar,
  });
  const detailsCardPlacement = resolveThreadDetailsCardLayout({
    container,
    narrowestWidth: measurements.narrowestWidth ?? measurements.width,
    requestedWidth: measurements.detailsWidth ?? container.width / 5,
    lane,
    frame: layout.frame,
    overlapsDetailsCard: layout.overlapsDetailsCard,
    topInset: detailsCardTopInset,
  });
  const detailsCardMode: ThreadPanelPresentation = detailsCardPlacement ? "inline" : "popover";
  const inlineDetailsVisible = effectiveDetailsCardInlineOpen && detailsCardPlacement !== null;
  const scrollbarInsetEnd =
    inlineDetailsVisible && container.width > 0
      ? detailsCardPlacement.width + TIMELINE_DETAILS_HANDLE_CLEARANCE
      : 0;
  const gutter = measurements.timelineGutter;
  const timelinePaddingStart =
    scrollbarInsetEnd > 0 ? Math.max(0, Math.floor(layout.chat.left - gutter)) : null;
  const timelinePaddingEnd =
    timelinePaddingStart !== null
      ? Math.max(
          0,
          Math.floor(
            container.width -
              scrollbarInsetEnd -
              2 * gutter -
              timelinePaddingStart -
              layout.chat.width,
          ),
        )
      : null;
  const timelineScrollbar: {
    readonly insetEnd: number;
    readonly paddingStart: number | null;
    readonly paddingEnd: number | null;
  } = {
    insetEnd: scrollbarInsetEnd,
    paddingStart: timelinePaddingStart,
    paddingEnd: timelinePaddingEnd,
  };
  return {
    container,
    lane,
    layout,
    detailsCardTopInset,
    preferredDetailsCard,
    detailsCardPlacement,
    detailsCardMode,
    timelineScrollbar,
  };
}
