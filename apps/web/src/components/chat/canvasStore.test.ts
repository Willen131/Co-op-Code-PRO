import { EnvironmentId, ThreadId } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";
import {
  createChatCanvasStore,
  resolveChatCanvasModel,
  type ChatCanvasMeasurements,
} from "./canvasStore";
import type { ChatCanvasPreview } from "./chatCanvasLayout";

const threadRef = {
  environmentId: EnvironmentId.make("environment-1"),
  threadId: ThreadId.make("thread-1"),
};
const otherThreadRef = { ...threadRef, threadId: ThreadId.make("thread-2") };
const measurements = (width: number, height = 900): ChatCanvasMeasurements => ({
  width,
  height,
  padding: 48,
  maxChatWidth: 768,
  minChatWidth: 640,
  composerHeight: 180,
  timelineGutter: 0,
  findBar: null,
});
const preview: ChatCanvasPreview = {
  key: "browser:one",
  width: 320,
  position: null,
  source: { width: 1600, height: 1000 },
};

describe("chat canvas model", () => {
  it("shows the details card inline only where the canvas fits it beside the chat", () => {
    const resolve = (width: number, narrowestWidth = width) =>
      resolveChatCanvasModel({
        measurements: { ...measurements(width), narrowestWidth },
        detailsCardMeasurement: null,
        threadRef,
        preview: null,
        detailsCardInlineOpen: true,
      }).detailsCardMode;
    expect(resolve(1400)).toBe("inline");
    expect(resolve(900)).toBe("inline");
    expect(resolve(1400, 650)).toBe("popover");
  });

  it("moves the card into a popover when a preview below it leaves too little height", () => {
    const resolve = (fullContentHeight: number) =>
      resolveChatCanvasModel({
        measurements: measurements(1100, 300),
        detailsCardMeasurement: { threadRef, width: 280, fullContentHeight },
        threadRef,
        preview: { ...preview, position: { x: 760, y: 150 }, lastInteraction: "drag" },
        detailsCardInlineOpen: true,
      });
    const model = resolve(400);
    expect(model.layout.overlapsDetailsCard).toBe(true);
    expect(model.detailsCardMode).toBe("popover");
  });

  it("reserves the full sidebar before this thread has been measured", () => {
    const model = resolveChatCanvasModel({
      measurements: measurements(1100, 300),
      detailsCardMeasurement: { threadRef: otherThreadRef, width: 280, fullContentHeight: 400 },
      threadRef,
      preview: { ...preview, position: { x: 760, y: 150 }, lastInteraction: "drag" },
      detailsCardInlineOpen: true,
    });
    expect(model.layout.overlapsDetailsCard).toBe(true);
    expect(model.detailsCardMode).toBe("popover");
  });

  it("keeps state identity when a measurement repeats", () => {
    const store = createChatCanvasStore();
    store.getState().setMeasurements(measurements(1400));
    const before = store.getState();
    store.getState().setMeasurements(measurements(1400));
    store.getState().measureDetailsCard({ threadRef, width: 280, fullContentHeight: 300 });
    const measured = store.getState();
    store.getState().measureDetailsCard({ threadRef, width: 280, fullContentHeight: 300 });
    expect(measured.measurements).toBe(before.measurements);
    expect(store.getState()).toBe(measured);
    store.getState().setMeasurements({ ...measurements(1400), narrowestWidth: 900 });
    expect(store.getState().measurements.narrowestWidth).toBe(900);
    expect(store.getState()).not.toBe(measured);
  });

  it("computes timeline scrollbar inset and aligned padding when inline details are open", () => {
    const wide = resolveChatCanvasModel({
      measurements: {
        ...measurements(1500),
        detailsWidth: 300,
        maxChatWidth: 736,
        timelineGutter: 6,
      },
      detailsCardMeasurement: null,
      threadRef,
      preview: null,
      detailsCardInlineOpen: true,
    });
    expect(wide.detailsCardPlacement?.width).toBe(300);
    expect(wide.layout.chat).toEqual({ left: 382, width: 736, insetStart: 0, insetEnd: 0 });
    expect(wide.timelineScrollbar).toEqual({
      insetEnd: 304,
      paddingStart: 376,
      paddingEnd: 72,
    });

    const pushedLeft = resolveChatCanvasModel({
      measurements: {
        ...measurements(1056),
        detailsWidth: 320,
        maxChatWidth: 736,
        timelineGutter: 6,
      },
      detailsCardMeasurement: null,
      threadRef,
      preview: null,
      detailsCardInlineOpen: true,
    });
    expect(pushedLeft.detailsCardPlacement?.width).toBe(320);
    expect(pushedLeft.layout.chat).toEqual({ left: 48, width: 656, insetStart: 0, insetEnd: 304 });
    expect(pushedLeft.timelineScrollbar).toEqual({
      insetEnd: 324,
      paddingStart: 42,
      paddingEnd: 22,
    });

    const overlayScrollbar = resolveChatCanvasModel({
      measurements: {
        ...measurements(1056),
        detailsWidth: 320,
        maxChatWidth: 736,
        timelineGutter: 0,
      },
      detailsCardMeasurement: null,
      threadRef,
      preview: null,
      detailsCardInlineOpen: true,
    });
    expect(overlayScrollbar.timelineScrollbar).toEqual({
      insetEnd: 324,
      paddingStart: 48,
      paddingEnd: 28,
    });

    for (const detailsWidth of [260, 340, 420]) {
      const resized = resolveChatCanvasModel({
        measurements: {
          ...measurements(1400),
          detailsWidth,
          maxChatWidth: 736,
          timelineGutter: 6,
        },
        detailsCardMeasurement: null,
        threadRef,
        preview: null,
        detailsCardInlineOpen: true,
      });
      const { insetEnd, paddingStart, paddingEnd } = resized.timelineScrollbar;
      expect(insetEnd).toBe(detailsWidth + 4);
      expect(paddingStart).not.toBeNull();
      expect(paddingEnd).not.toBeNull();
      expect(6 + paddingStart!).toBe(resized.layout.chat.left);
      expect(1400 - insetEnd - 12 - paddingStart! - paddingEnd!).toBe(resized.layout.chat.width);
    }
  });

  it("keeps non-negative padding without squeezing content under fractional DPR dimensions", () => {
    const cases = [
      { width: 1343.33, detailsWidth: 280, padding: 48, maxChatWidth: 736, timelineGutter: 6.5 },
      { width: 1055.5, detailsWidth: 320, padding: 48, maxChatWidth: 736, timelineGutter: 5.5 },
      { width: 720.25, detailsWidth: 240, padding: 4, maxChatWidth: 736, timelineGutter: 6.5 },
    ];
    for (const input of cases) {
      const model = resolveChatCanvasModel({
        measurements: {
          ...measurements(input.width),
          detailsWidth: input.detailsWidth,
          padding: input.padding,
          maxChatWidth: input.maxChatWidth,
          timelineGutter: input.timelineGutter,
        },
        detailsCardMeasurement: null,
        threadRef,
        preview: null,
        detailsCardInlineOpen: true,
      });
      const { insetEnd, paddingStart, paddingEnd } = model.timelineScrollbar;
      expect(insetEnd).toBe(input.detailsWidth + 4);
      expect(paddingStart).not.toBeNull();
      expect(paddingEnd).not.toBeNull();
      expect(paddingStart!).toBeGreaterThanOrEqual(0);
      expect(paddingEnd!).toBeGreaterThanOrEqual(0);
      const availableWidth =
        input.width - insetEnd - 2 * input.timelineGutter - paddingStart! - paddingEnd!;
      expect(availableWidth).toBeGreaterThanOrEqual(model.layout.chat.width);
    }
  });

  it("falls back to zero scrollbar inset when inline details are inactive, popover, unmeasured, or disabled", () => {
    const empty = { insetEnd: 0, paddingStart: null, paddingEnd: null };
    const closed = resolveChatCanvasModel({
      measurements: { ...measurements(1400), detailsWidth: 300, timelineGutter: 6 },
      detailsCardMeasurement: null,
      threadRef,
      preview: null,
      detailsCardInlineOpen: false,
    });
    expect(closed.timelineScrollbar).toEqual(empty);

    const popover = resolveChatCanvasModel({
      measurements: { ...measurements(1400), narrowestWidth: 650, timelineGutter: 6 },
      detailsCardMeasurement: null,
      threadRef,
      preview: null,
      detailsCardInlineOpen: true,
    });
    expect(popover.detailsCardMode).toBe("popover");
    expect(popover.timelineScrollbar).toEqual(empty);

    const unmeasured = resolveChatCanvasModel({
      measurements: { ...measurements(0, 0), timelineGutter: 6 },
      detailsCardMeasurement: null,
      threadRef,
      preview: null,
      detailsCardInlineOpen: true,
    });
    expect(unmeasured.timelineScrollbar).toEqual(empty);

    const disabled = resolveChatCanvasModel({
      measurements: {
        ...measurements(1056),
        detailsWidth: 320,
        maxChatWidth: 736,
        timelineGutter: 6,
      },
      detailsCardMeasurement: null,
      threadRef,
      preview: null,
      detailsCardInlineOpen: true,
      detailsCardEnabled: false,
    });
    expect(disabled.timelineScrollbar).toEqual(empty);
    expect(disabled.layout.chat).toEqual({ left: 160, width: 736, insetStart: 0, insetEnd: 0 });
  });
});
