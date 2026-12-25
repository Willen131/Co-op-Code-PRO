interface ObservedAnimation {
  element: HTMLElement | SVGElement;
  intersecting: boolean;
}

const animations = new Map<Element, ObservedAnimation>();
let observer: IntersectionObserver | null = null;
let reducedMotion: MediaQueryList | null = null;

function updateDocumentAnimationState() {
  if (typeof document === "undefined") return;
  const running = document.visibilityState === "visible" && !reducedMotion?.matches;
  document.documentElement.style.setProperty(
    "--visible-animation-state",
    running ? "running" : "paused",
  );
}

function ensureGlobalListeners() {
  if (reducedMotion !== null || typeof window === "undefined" || typeof document === "undefined") {
    return;
  }
  reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
  reducedMotion.addEventListener("change", updateAnimations);
  document.addEventListener("visibilitychange", updateAnimations);
}

function updateAnimation(animation: ObservedAnimation) {
  const running =
    animation.intersecting && document.visibilityState === "visible" && !reducedMotion?.matches;
  animation.element.style.setProperty("--visible-animation-state", running ? "running" : "paused");
  animation.element.style.setProperty(
    "--visible-animation-will-change",
    running ? "transform" : "auto",
  );
}

function updateAnimations() {
  updateDocumentAnimationState();
  for (const animation of animations.values()) updateAnimation(animation);
}

export function syncDocumentVisibleAnimationState() {
  ensureGlobalListeners();
  updateDocumentAnimationState();
}

export function observeVisibleAnimation(element: HTMLElement | SVGElement | null) {
  if (element === null) return;
  ensureGlobalListeners();
  updateDocumentAnimationState();
  if (observer === null && typeof IntersectionObserver !== "undefined") {
    observer = new IntersectionObserver((entries, source) => {
      if (source !== observer) return;
      for (const entry of entries) {
        const animation = animations.get(entry.target);
        if (!animation) continue;
        animation.intersecting = entry.isIntersecting;
        updateAnimation(animation);
      }
    });
  }

  const animation = { element, intersecting: true };
  animations.set(element, animation);
  updateAnimation(animation);
  observer?.observe(element);

  return () => {
    if (animations.get(element) !== animation) return;
    animations.delete(element);
    observer?.unobserve(element);
    element.style.setProperty("--visible-animation-state", "paused");
    element.style.setProperty("--visible-animation-will-change", "auto");
  };
}
