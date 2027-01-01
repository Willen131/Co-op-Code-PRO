interface ObservedAnimation {
  element: HTMLElement | SVGElement;
  intersecting: boolean;
}

interface DocumentAnimationState {
  doc: Document;
  animations: Map<Element, ObservedAnimation>;
  observer: IntersectionObserver | null;
  reducedMotion: MediaQueryList | null;
  onChange: () => void;
  synced: boolean;
}

const documents = new Map<Document, DocumentAnimationState>();

function isDocumentRunning(state: DocumentAnimationState): boolean {
  return state.doc.visibilityState === "visible" && !state.reducedMotion?.matches;
}

function updateDocumentAnimationState(state: DocumentAnimationState) {
  const running = isDocumentRunning(state);
  state.doc.documentElement.style.setProperty(
    "--visible-animation-state",
    running ? "running" : "paused",
  );
}

function updateAnimation(state: DocumentAnimationState, animation: ObservedAnimation) {
  const running = animation.intersecting && isDocumentRunning(state);
  animation.element.style.setProperty("--visible-animation-state", running ? "running" : "paused");
  animation.element.style.setProperty(
    "--visible-animation-will-change",
    running ? "transform" : "auto",
  );
}

function updateDocumentAnimations(state: DocumentAnimationState) {
  updateDocumentAnimationState(state);
  for (const animation of state.animations.values()) {
    updateAnimation(state, animation);
  }
}

function getOrCreateDocumentState(doc: Document): DocumentAnimationState {
  const existing = documents.get(doc);
  if (existing) return existing;

  const view = doc.defaultView ?? (typeof window !== "undefined" ? window : null);
  const reducedMotion = view?.matchMedia?.("(prefers-reduced-motion: reduce)") ?? null;

  const state: DocumentAnimationState = {
    doc,
    animations: new Map(),
    observer: null,
    reducedMotion,
    onChange: () => updateDocumentAnimations(state),
    synced: false,
  };

  reducedMotion?.addEventListener("change", state.onChange);
  doc.addEventListener("visibilitychange", state.onChange);
  documents.set(doc, state);
  return state;
}

function releaseSecondaryDocumentState(state: DocumentAnimationState) {
  const isPrimaryDoc = typeof document !== "undefined" && state.doc === document;
  if (isPrimaryDoc || state.synced || state.animations.size > 0) return;
  state.observer?.disconnect();
  state.observer = null;
  state.reducedMotion?.removeEventListener("change", state.onChange);
  state.doc.removeEventListener("visibilitychange", state.onChange);
  documents.delete(state.doc);
}

export function syncDocumentVisibleAnimationState(targetDoc?: Document) {
  const doc = targetDoc ?? (typeof document !== "undefined" ? document : null);
  if (!doc) return;
  const state = getOrCreateDocumentState(doc);
  state.synced = true;
  updateDocumentAnimationState(state);
}

export function observeVisibleAnimation(element: HTMLElement | SVGElement | null) {
  if (element === null) return;
  const doc = element.ownerDocument;
  if (!doc) return;

  const state = getOrCreateDocumentState(doc);
  updateDocumentAnimationState(state);

  if (state.observer === null) {
    const ObserverCtor =
      doc.defaultView !== null
        ? (doc.defaultView.IntersectionObserver ?? null)
        : typeof document !== "undefined" &&
            doc === document &&
            typeof IntersectionObserver !== "undefined"
          ? IntersectionObserver
          : null;
    if (ObserverCtor) {
      state.observer = new ObserverCtor((entries, source) => {
        if (source !== state.observer) return;
        for (const entry of entries) {
          const animation = state.animations.get(entry.target);
          if (!animation) continue;
          animation.intersecting = entry.isIntersecting;
          updateAnimation(state, animation);
        }
      });
    }
  }

  const previous = state.animations.get(element);
  const animation: ObservedAnimation = {
    element,
    intersecting: previous ? previous.intersecting : state.observer === null,
  };
  state.animations.set(element, animation);
  updateAnimation(state, animation);
  if (!previous) state.observer?.observe(element);

  return () => {
    if (state.animations.get(element) !== animation) return;
    state.animations.delete(element);
    if (state.animations.size > 0) {
      state.observer?.unobserve(element);
    } else {
      state.observer?.disconnect();
      state.observer = null;
    }
    element.style.removeProperty("--visible-animation-state");
    element.style.removeProperty("--visible-animation-will-change");
    releaseSecondaryDocumentState(state);
  };
}
