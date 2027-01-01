import type { DesktopAppActivationRequest } from "@coop-code/contracts";
import { useEffect, useEffectEvent, useRef } from "react";

import { useOpenLocalWorkspace } from "../../hooks/useOpenLocalWorkspace";

export function DesktopAppActivationCoordinator() {
  const openLocalWorkspace = useOpenLocalWorkspace();
  const queueRef = useRef(Promise.resolve());
  const activation = window.desktopBridge?.appActivation;
  const ready = activation !== undefined && openLocalWorkspace.ready;

  const processRequest = useEffectEvent(async (request: DesktopAppActivationRequest) =>
    openLocalWorkspace.open(request),
  );

  useEffect(() => {
    if (!ready || activation === undefined) return;

    const controller = new AbortController();
    const unsubscribe = activation.onRequest((request) => {
      queueRef.current = queueRef.current.then(async () => {
        const response = await processRequest(request);
        await activation.complete(response);
      });
      queueRef.current = queueRef.current.catch(() => undefined);
    });
    // Skip readiness if React runs cleanup before this subscription can receive requests.
    queueMicrotask(() => {
      if (!controller.signal.aborted) void activation.setReady(true).catch(() => undefined);
    });
    return () => {
      controller.abort();
      void activation.setReady(false).catch(() => undefined);
      unsubscribe();
    };
  }, [activation, ready]);

  return null;
}
