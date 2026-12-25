import { startTransition, useEffect, useState, type ReactNode } from "react";

export function ProgressiveMount({
  children,
  fallback = null,
  immediate = false,
}: {
  children: ReactNode;
  fallback?: ReactNode;
  immediate?: boolean;
}) {
  const [ready, setReady] = useState(immediate);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- yield the initial commit even when the router already runs in a transition
  useEffect(() => {
    if (ready) return;
    const frame = requestAnimationFrame(() => startTransition(() => setReady(true)));
    return () => cancelAnimationFrame(frame);
  }, [ready]);
  return ready || immediate ? children : fallback;
}

export function useProgressiveCount(total: number, batch: number) {
  const [count, setCount] = useState(batch);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- schedule one bounded group per browser frame until the list is mounted
  useEffect(() => {
    if (count >= total) return;
    const frame = requestAnimationFrame(() => startTransition(() => setCount(count + batch)));
    return () => cancelAnimationFrame(frame);
  }, [batch, count, total]);
  return count;
}

export function MountNearViewport({
  children,
  id,
  className,
}: {
  children: ReactNode;
  id?: string | undefined;
  className: string;
}) {
  const [visible, setVisible] = useState(false);
  if (visible) return children;
  return (
    <div
      id={id}
      aria-busy="true"
      className={className}
      ref={(node) => {
        if (!node) return;
        const observer = new IntersectionObserver(
          (entries) => {
            if (entries.some((entry) => entry.isIntersecting)) {
              observer.disconnect();
              startTransition(() => setVisible(true));
            }
          },
          { rootMargin: "240px" },
        );
        observer.observe(node);
        return () => observer.disconnect();
      }}
    />
  );
}
