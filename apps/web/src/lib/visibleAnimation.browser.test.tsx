import { createRef } from "react";
import { expect, it, vi } from "vite-plus/test";
import { render } from "../../test/render";
import { ActivityShimmerOverlay, ActivityStatusDot } from "../components/chat/TimelineRowParts";
import { Skeleton } from "../components/ui/skeleton";
import { Spinner } from "../components/ui/spinner";
import { SpotlightStatusIcon } from "../components/sidebar/SidebarSpotlightSection";
import { observeVisibleAnimation, syncDocumentVisibleAnimationState } from "./visibleAnimation";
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
  expect(disconnect).not.toHaveBeenCalled();
  await screen.rerender(<ActivityShimmerOverlay>Working</ActivityShimmerOverlay>);
  expect(cleanup).toHaveBeenCalledTimes(count);
  expect(disconnect).toHaveBeenCalledTimes(1);
  const overlay = document.querySelector<HTMLElement>(".live-activity-focus");
  await vi.waitFor(() => {
    expect(overlay?.style.getPropertyValue("--visible-animation-state")).toBe("running");
  });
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

it("removes inline animation properties on cleanup so reused nodes inherit document state and still pause when hidden", async () => {
  syncDocumentVisibleAnimationState();
  await using screen = await render(
    <div data-testid="reused-host">
      <span className="animate-skeleton block size-4" data-testid="reused-node" />
    </div>,
  );
  const node = screen.getByTestId("reused-node").element() as HTMLElement;

  const stop = observeVisibleAnimation(node);
  expect(node.style.getPropertyValue("--visible-animation-state")).toBe("paused");
  expect(node.style.getPropertyValue("--visible-animation-will-change")).toBe("auto");
  await vi.waitFor(() => {
    expect(node.style.getPropertyValue("--visible-animation-state")).toBe("running");
    expect(node.style.getPropertyValue("--visible-animation-will-change")).toBe("transform");
  });

  stop?.();
  expect(node.style.getPropertyValue("--visible-animation-state")).toBe("");
  expect(node.style.getPropertyValue("--visible-animation-will-change")).toBe("");
  expect(getComputedStyle(node).animationPlayState).toBe("running");

  using visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
  document.dispatchEvent(new Event("visibilitychange"));
  expect(getComputedStyle(node).animationPlayState).toBe("paused");

  visibility.mockReturnValue("visible");
  document.dispatchEvent(new Event("visibilitychange"));
  expect(getComputedStyle(node).animationPlayState).toBe("running");
});

it("inherits document state for Skeleton and pauses observed animations independently per ownerDocument", async () => {
  syncDocumentVisibleAnimationState();
  await using screen = await render(
    <div>
      <Skeleton data-testid="skel" className="size-4" />
      <Spinner data-testid="spin" />
    </div>,
  );
  const skel = screen.getByTestId("skel").element() as HTMLElement;
  const spin = screen.getByTestId("spin").element() as SVGElement;
  expect(getComputedStyle(skel).animationPlayState).toBe("running");
  expect(getComputedStyle(skel).animationIterationCount).toBe("3");
  expect(skel.style.getPropertyValue("--visible-animation-state")).toBe("");
  await vi.waitFor(() => {
    expect(spin.style.getPropertyValue("--visible-animation-state")).toBe("running");
  });

  const secondaryDoc = document.implementation.createHTMLDocument("popout");
  const secondaryNode = secondaryDoc.createElement("span");
  secondaryDoc.body.appendChild(secondaryNode);

  let secondaryState: DocumentVisibilityState = "visible";
  Object.defineProperty(secondaryDoc, "visibilityState", {
    configurable: true,
    get: () => secondaryState,
  });

  const stop = observeVisibleAnimation(secondaryNode);
  expect(secondaryNode.style.getPropertyValue("--visible-animation-state")).toBe("running");
  expect(secondaryDoc.documentElement.style.getPropertyValue("--visible-animation-state")).toBe(
    "running",
  );

  secondaryState = "hidden";
  secondaryDoc.dispatchEvent(new Event("visibilitychange"));
  expect(secondaryNode.style.getPropertyValue("--visible-animation-state")).toBe("paused");
  expect(secondaryDoc.documentElement.style.getPropertyValue("--visible-animation-state")).toBe(
    "paused",
  );
  // Primary document remains running when secondary document is hidden.
  expect(getComputedStyle(skel).animationPlayState).toBe("running");
  expect(spin.style.getPropertyValue("--visible-animation-state")).toBe("running");

  stop?.();
  expect(secondaryNode.style.getPropertyValue("--visible-animation-state")).toBe("");
});

it("starts observed animations paused until intersecting and keeps offscreen nodes paused", async () => {
  syncDocumentVisibleAnimationState();
  await using screen = await render(
    <div>
      <span data-testid="onscreen" className="block size-4" />
      <span
        data-testid="offscreen"
        style={{ position: "fixed", top: "6000px", left: "0px", width: "16px", height: "16px" }}
      />
    </div>,
  );
  const onscreen = screen.getByTestId("onscreen").element() as HTMLElement;
  const offscreen = screen.getByTestId("offscreen").element() as HTMLElement;

  const stopOnscreen = observeVisibleAnimation(onscreen);
  const stopOffscreen = observeVisibleAnimation(offscreen);
  expect(onscreen.style.getPropertyValue("--visible-animation-state")).toBe("paused");
  expect(onscreen.style.getPropertyValue("--visible-animation-will-change")).toBe("auto");
  expect(offscreen.style.getPropertyValue("--visible-animation-state")).toBe("paused");
  expect(offscreen.style.getPropertyValue("--visible-animation-will-change")).toBe("auto");

  await vi.waitFor(() => {
    expect(onscreen.style.getPropertyValue("--visible-animation-state")).toBe("running");
    expect(onscreen.style.getPropertyValue("--visible-animation-will-change")).toBe("transform");
  });
  expect(offscreen.style.getPropertyValue("--visible-animation-state")).toBe("paused");
  expect(offscreen.style.getPropertyValue("--visible-animation-will-change")).toBe("auto");

  stopOnscreen?.();
  stopOffscreen?.();
});

it("disconnects the primary IntersectionObserver only when observed count drops to zero", async () => {
  syncDocumentVisibleAnimationState();
  await using screen = await render(
    <div>
      <span data-testid="first" className="block size-4" />
      <span data-testid="second" className="block size-4" />
      <span data-testid="third" className="block size-4" />
    </div>,
  );
  const first = screen.getByTestId("first").element() as HTMLElement;
  const second = screen.getByTestId("second").element() as HTMLElement;
  const third = screen.getByTestId("third").element() as HTMLElement;

  using unobserve = vi.spyOn(IntersectionObserver.prototype, "unobserve");
  using disconnect = vi.spyOn(IntersectionObserver.prototype, "disconnect");

  const stopFirst = observeVisibleAnimation(first);
  const stopSecond = observeVisibleAnimation(second);

  stopFirst?.();
  expect(unobserve).toHaveBeenCalledWith(first);
  expect(disconnect).not.toHaveBeenCalled();

  stopSecond?.();
  expect(disconnect).toHaveBeenCalledTimes(1);

  const stopThird = observeVisibleAnimation(third);
  await vi.waitFor(() => {
    expect(third.style.getPropertyValue("--visible-animation-state")).toBe("running");
  });
  stopThird?.();
  expect(disconnect).toHaveBeenCalledTimes(2);
});
