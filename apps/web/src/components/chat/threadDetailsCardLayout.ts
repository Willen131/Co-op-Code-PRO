import type { PreviewMiniPlayerFrame } from "../preview/previewMiniPlayerLayout";
import { DETAILS_CARD_CLEARANCE } from "./chatCanvasLayout";

export const THREAD_DETAILS_CARD_GAP = 12;
export const MIN_THREAD_DETAILS_WIDTH = 220;

export function maxInlineDetailsWidth(
  canvasWidth: number,
  lane: { padding: number; minChatWidth: number },
) {
  return Math.floor(
    canvasWidth -
      THREAD_DETAILS_CARD_GAP -
      DETAILS_CARD_CLEARANCE -
      lane.padding -
      Math.min(lane.minChatWidth, 360),
  );
}

export function resolveThreadDetailsCardDensity(
  height: number,
  content: { full: number; compact: number },
) {
  if (content.full === 0 || content.full <= height) return "full";
  if (content.compact === 0 || content.compact <= height) return "compact";
  return "essential";
}

export function resolveThreadDetailsCardLayout({
  container,
  narrowestWidth = container.width,
  lane,
  frame,
  requestedWidth = container.width / 5,
  overlapsDetailsCard = false,
  topInset = 0,
}: {
  container: { width: number; height: number };
  // While a panel animates the container, the card fits only if it fits at both ends.
  narrowestWidth?: number;
  lane: { padding: number; minChatWidth: number };
  frame: PreviewMiniPlayerFrame | null;
  overlapsDetailsCard?: boolean;
  requestedWidth?: number;
  topInset?: number;
}) {
  const gap = THREAD_DETAILS_CARD_GAP;
  const maxWidth = maxInlineDetailsWidth(Math.min(narrowestWidth, container.width), lane);
  if (maxWidth < MIN_THREAD_DETAILS_WIDTH) return null;
  const width = Math.min(maxWidth, Math.max(MIN_THREAD_DETAILS_WIDTH, Math.round(requestedWidth)));
  const x = container.width - width;
  const y = topInset;
  const height =
    overlapsDetailsCard && frame && frame.x + frame.width > x - gap && frame.x < x + width + gap
      ? Math.min(container.height - y - gap, frame.y - y - gap)
      : container.height - y;
  if (height < 160) return null;
  return {
    x,
    right: 0,
    width,
    y,
    height,
  } as const;
}
