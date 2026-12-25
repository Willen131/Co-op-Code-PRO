import { createRef } from "react";
import { expect, it, vi } from "vite-plus/test";
import { render } from "../../test/render";
import { ActivityShimmerOverlay, ActivityStatusDot } from "../components/chat/TimelineRowParts";
import { Spinner } from "../components/ui/spinner";
import { SpotlightStatusIcon } from "../components/sidebar/SidebarSpotlightSection";
import { syncDocumentVisibleAnimationState } from "./visibleAnimation";
import "../index.css";
import "../components/chat/taskProgressCard.css";
import "../components/sidebar/sidebarFusion.css";

it("keeps a stable spinner attachment and observes a standalone shimmer", async () => {
  const cleanup = vi.fn();
  const attach = vi.fn(() => cleanup);
  await using screen = await render(<Spinner ref={attach} />);
  const count = attach.mock.calls.length;
  using unobserve = vi.spyOn(IntersectionObserver.prototype, "unobserve");
  using disconnect = vi.spyOn(IntersectionObserver.prototype, "disconnect");
  await screen.rerender(<Spinner ref={attach} tone="muted" />);
  expect(attach).toHaveBeenCalledTimes(count);
  expect(unobserve).not.toHaveBeenCalled();
  await screen.rerender(<ActivityShimmerOverlay>Working</ActivityShimmerOverlay>);
  expect(cleanup).toHaveBeenCalledTimes(count);
  expect(disconnect).not.toHaveBeenCalled();
  const overlay = document.querySelector<HTMLElement>(".live-activity-focus");
  expect(overlay?.style.getPropertyValue("--visible-animation-state")).toBe("running");
});

it("keeps visible activity running beyond five seconds with a caller ref", async () => {
  const ref = createRef<SVGSVGElement>();
  await using screen = await render(
    <div data-testid="activity">
      <Spinner ref={ref} style={{ color: "red" }} />
      <ActivityStatusDot />
      <SpotlightStatusIcon liveState="running" />
      <SpotlightStatusIcon liveState="approval" />
    </div>,
  );
  const activity = screen.getByTestId("activity").element();
  expect(ref.current?.style.color).toBe("red");
  const nodes = activity.querySelectorAll(
    ":scope > svg:first-child, :scope > span:nth-child(2), [data-sidebar-fusion-spinner-arc], [data-sidebar-fusion-pulse]",
  );
  expect(nodes).toHaveLength(4);
  const iterations = new Promise<void>((resolve) => {
    const arc = activity.querySelector("[data-sidebar-fusion-spinner-arc]")!;
    const onIteration = (event: Event) => {
      if ((event as AnimationEvent).elapsedTime <= 5) return;
      arc.removeEventListener("animationiteration", onIteration);
      resolve();
    };
    arc.addEventListener("animationiteration", onIteration);
  });
  await iterations;
  for (const node of nodes) {
    expect(getComputedStyle(node).animationIterationCount).toBe("infinite");
    expect(getComputedStyle(node).animationPlayState).toBe("running");
    const animation = node.getAnimations()[0]!;
    expect(Number(animation.currentTime)).toBeGreaterThan(5000);
    expect(animation.playState).toBe("running");
  }
});

it("pauses infinite utility and task-plan animations when document visibility becomes hidden", async () => {
  syncDocumentVisibleAnimationState();
  await using screen = await render(
    <div data-testid="gated">
      <span className="animate-skeleton block size-4" />
      <span className="animate-status-pulse block size-2" />
      <span className="animate-status-ping block size-2" />
      <svg viewBox="0 0 16 16" width="16" height="16">
        <circle cx="8" cy="8" r="6" data-task-plan-spinner-arc="" />
      </svg>
    </div>,
  );
  const gated = screen.getByTestId("gated").element();
  const nodes = gated.querySelectorAll("span, [data-task-plan-spinner-arc]");
  expect(nodes).toHaveLength(4);
  for (const node of nodes) {
    expect(getComputedStyle(node).animationPlayState).toBe("running");
  }

  using visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
  document.dispatchEvent(new Event("visibilitychange"));
  for (const node of nodes) {
    expect(getComputedStyle(node).animationPlayState).toBe("paused");
  }

  visibility.mockReturnValue("visible");
  document.dispatchEvent(new Event("visibilitychange"));
  for (const node of nodes) {
    expect(getComputedStyle(node).animationPlayState).toBe("running");
  }
});
