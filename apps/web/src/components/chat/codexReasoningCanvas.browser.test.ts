import { expect, it, vi } from "vite-plus/test";
import { createReasoningCanvasController } from "./codexReasoningCanvas";

it("pauses continuous slider frames and keeps the static reduced-motion thumb interactive", () => {
  const media = window.matchMedia("(prefers-reduced-motion: reduce)");
  using reduced = vi.spyOn(media, "matches", "get").mockReturnValue(false);
  using query = vi.spyOn(window, "matchMedia").mockReturnValue(media);
  using visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
  using frames = vi.spyOn(window, "requestAnimationFrame");
  using cancel = vi.spyOn(window, "cancelAnimationFrame");
  const track = document.createElement("div");
  const canvas = document.createElement("canvas");
  track.style.width = "260px";
  track.append(canvas);
  document.body.append(track);
  const props = { levelCount: 4, selectedIndex: 3, isUltra: true, fastMode: true };
  const controller = createReasoningCanvasController(canvas, track, props);
  try {
    expect(query).toHaveBeenCalledWith("(prefers-reduced-motion: reduce)");
    expect(frames).toHaveBeenCalledTimes(1);
    visibility.mockReturnValue("hidden");
    document.dispatchEvent(new Event("visibilitychange"));
    expect(cancel).toHaveBeenCalledWith(frames.mock.results[0]?.value);
    controller.syncProps({ ...props, selectedIndex: 1 });
    controller.setHover(true);
    expect(frames).toHaveBeenCalledTimes(1);
    reduced.mockReturnValue(true);
    visibility.mockReturnValue("visible");
    document.dispatchEvent(new Event("visibilitychange"));
    const initial = canvas.toDataURL();
    expect(controller.pointerDown(250)).toBe(3);
    expect(controller.pointerMove(10)).toBe(0);
    expect(canvas.toDataURL()).not.toBe(initial);
    expect(controller.pointerUp(10)).toBe(0);
    expect(frames).toHaveBeenCalledTimes(1);
    reduced.mockReturnValue(false);
    media.dispatchEvent(new Event("change"));
    expect(frames).toHaveBeenCalledTimes(2);
  } finally {
    controller.destroy();
    track.remove();
  }
  expect(cancel).toHaveBeenCalledWith(frames.mock.results[1]?.value);
  media.dispatchEvent(new Event("change"));
  document.dispatchEvent(new Event("visibilitychange"));
  expect(frames).toHaveBeenCalledTimes(2);
});
