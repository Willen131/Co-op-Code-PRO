import {
  DesktopThreadNotificationDelivery,
  DesktopThreadNotificationTarget,
  EnvironmentId,
  ThreadId,
  type ScopedThreadRef,
} from "@coop-code/contracts";
import { threadKey } from "@coop-code/client-runtime/state/entities";
import * as Schema from "effect/Schema";
import { isWindowsPlatform } from "../lib/utils";
import { threadNotificationTag } from "../threadNotifications";

interface Delivery {
  ref: ScopedThreadRef;
  title: string;
  body: string;
  source: string;
  openLabel: string;
  completion: boolean;
  fallback: () => void;
}

interface Pending {
  deliveryId: string;
  delivery: Delivery;
  native: boolean;
  web?: Notification;
}

const isTarget = Schema.is(DesktopThreadNotificationTarget);
const isDelivery = Schema.is(DesktopThreadNotificationDelivery);
// Keep the same number of fallback callbacks as the host's active WinRT tickets.
const MAX_PENDING_NOTIFICATIONS = 64;
// Bound remembered withdrawals so repeated opens stay deduplicated across long sessions.
const MAX_WITHDRAWN_NATIVE = 512;
let sequence = 0;

function destination(value: unknown): ScopedThreadRef | null {
  if (!isTarget(value)) return null;
  return {
    environmentId: EnvironmentId.make(value.environmentId),
    threadId: ThreadId.make(value.threadId),
  };
}

export function createThreadNotificationDelivery(open: (ref: ScopedThreadRef) => void) {
  const bridge = window.desktopBridge;
  const pending = new Map<string, Pending>();
  const withdrawnNative = new Set<string>();
  let disposed = false;

  function rememberWithdrawn(key: string) {
    withdrawnNative.delete(key);
    withdrawnNative.add(key);
    if (withdrawnNative.size > MAX_WITHDRAWN_NATIVE) {
      const oldest = withdrawnNative.values().next().value;
      if (oldest !== undefined) withdrawnNative.delete(oldest);
    }
  }

  function dismissNative(ref: ScopedThreadRef) {
    if (!bridge?.dismissThreadNotification) return;
    const target = destination(ref);
    if (!target) return;
    const key = threadKey(target);
    if (withdrawnNative.has(key)) return;
    rememberWithdrawn(key);
    void bridge.dismissThreadNotification(target).catch((error: unknown) => {
      withdrawnNative.delete(key);
      console.warn("Could not dismiss the native notification", error);
    });
  }

  function withdrawNative(entry: Pending) {
    if (!entry.native) return;
    entry.native = false;
    dismissNative(entry.delivery.ref);
  }

  function dismiss(matches: (key: string) => boolean) {
    for (const [key, entry] of pending) {
      if (!matches(key)) continue;
      pending.delete(key);
      entry.web?.close();
      withdrawNative(entry);
    }
  }

  function dismissThread(ref: ScopedThreadRef) {
    const key = threadKey(ref);
    const entry = pending.get(key);
    if (entry) {
      pending.delete(key);
      entry.web?.close();
      withdrawNative(entry);
      return;
    }
    if (!disposed) dismissNative(ref);
  }

  function showWeb(entry: Pending) {
    const { ref, title, body, completion, fallback } = entry.delivery;
    const key = threadKey(ref);
    if (disposed || pending.get(key) !== entry || entry.web) return;
    withdrawNative(entry);
    const forget = () => {
      if (pending.get(key) === entry) pending.delete(key);
    };
    try {
      if (typeof Notification !== "undefined" && Notification.permission === "granted") {
        const web = new Notification(title, {
          body,
          icon: "/icon-192x192.png",
          tag: threadNotificationTag(ref.environmentId, ref.threadId),
          silent: true,
          requireInteraction: completion && isWindowsPlatform(navigator.platform),
        });
        entry.web = web;
        web.addEventListener("close", forget);
        web.addEventListener("error", () => {
          if (pending.get(key) !== entry) return;
          forget();
          fallback();
        });
        web.addEventListener("click", () => {
          if (pending.get(key) !== entry) return;
          forget();
          web.close();
          window.focus();
          void bridge?.revealWindow().catch((error: unknown) => {
            console.warn("Could not reveal the desktop window", error);
          });
          open(ref);
        });
        return;
      }
    } catch (error) {
      console.warn("Web notification delivery failed", error);
    }
    forget();
    fallback();
  }

  // A tray restore can recreate the renderer. The host retains the validated target.
  const stopActivation = bridge?.onThreadNotificationActivated?.((value) => {
    const ref = destination(value);
    if (!disposed && ref) open(ref);
  });
  const stopFailure = bridge?.onThreadNotificationFailed?.((value) => {
    if (!isDelivery(value)) return;
    const ref = destination(value);
    const entry = ref && pending.get(threadKey(ref));
    if (entry?.native && entry.deliveryId === value.deliveryId) {
      entry.native = false;
      showWeb(entry);
    }
  });

  function show(delivery: Delivery) {
    if (disposed) return;
    const { ref, title, body, source, openLabel } = delivery;
    const key = threadKey(ref);
    const previous = pending.get(key);
    if (previous) pending.delete(key);
    if (pending.size >= MAX_PENDING_NOTIFICATIONS) {
      const oldest = pending.keys().next().value;
      dismiss((candidate) => candidate === oldest);
    }
    const deliveryId = `${Date.now()}-${++sequence}`;
    const entry: Pending = { deliveryId, delivery, native: false };
    pending.set(key, entry);
    previous?.web?.close();
    if (!bridge?.showThreadNotification || !stopActivation || !isTarget(ref)) {
      if (previous) withdrawNative(previous);
      showWeb(entry);
      return;
    }
    entry.native = true;
    withdrawnNative.delete(key);
    const send = async () => {
      try {
        return await bridge.showThreadNotification?.({
          ...ref,
          deliveryId,
          title,
          body,
          source,
          openLabel,
        });
      } catch (error) {
        console.warn("Native notification delivery failed", error);
        return false;
      }
    };
    void send().then((shown) => {
      if (!shown) {
        entry.native = false;
        showWeb(entry);
      }
    });
  }

  return {
    show,
    dismiss,
    dismissThread,
    dispose() {
      disposed = true;
      stopActivation?.();
      stopFailure?.();
      dismiss(() => true);
      withdrawnNative.clear();
    },
  };
}
