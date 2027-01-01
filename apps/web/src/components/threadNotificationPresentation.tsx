import { threadKey } from "@coop-code/client-runtime/state/entities";
import type { ScopedThreadRef } from "@coop-code/contracts";
import type { AnyRouter } from "@tanstack/react-router";
import type { AtomRegistry } from "effect/reactivity";
import { msg } from "gt-react";
import {
  CircleAlertIcon,
  CircleCheckIcon,
  ClipboardCheckIcon,
  MessageCircleQuestionIcon,
  ShieldQuestionIcon,
} from "lucide-react";

import { getClientSettings } from "../hooks/useSettings";
import { m } from "../i18n/messages";
import { environmentSummaries } from "../state/presentation";
import {
  hasDesktopNotifications,
  hasNotificationSound,
  playNotificationSound,
} from "../threadNotifications";
import type { SidebarThreadStatus } from "./Sidebar.logic";
import type { ThreadNotificationKind } from "./ThreadNotificationCoordinator.logic";
import { createThreadNotificationDelivery } from "./threadNotificationDelivery";
import { toastManager } from "./ui/toast";

type ToastId = ReturnType<typeof toastManager.add>;
const VISIBLE_DURATION_MS = 6_500;

interface NotificationContent {
  readonly ref: ScopedThreadRef;
  readonly kind: ThreadNotificationKind;
  readonly status: SidebarThreadStatus;
  readonly title: string;
  readonly body: string;
  readonly plan: boolean;
}

export function createThreadNotificationPresentation(
  registry: AtomRegistry.AtomRegistry,
  router: AnyRouter,
  focusedKey: () => string | null,
  dismissUnread: (matches: (key: string) => boolean) => void,
) {
  // Toast ids by thread key, so hiding or opening a thread, or removing its environment, closes them.
  const openToasts = new Map<string, Set<ToastId>>();
  const forgetToast = (key: string, toastId: ToastId) => {
    const ids = openToasts.get(key);
    if (ids?.delete(toastId) && ids.size === 0) openToasts.delete(key);
  };
  const closeToasts = (shouldClose: (key: string) => boolean) => {
    for (const [key, toastIds] of openToasts) {
      if (!shouldClose(key)) continue;
      for (const toastId of toastIds) toastManager.close(toastId);
      openToasts.delete(key);
    }
  };
  const delivery = createThreadNotificationDelivery((ref) => {
    dismissThread(ref);
    void router.navigate({ to: "/$environmentId/$threadId", params: ref });
  });
  const closeNotifications = delivery.dismiss;
  const dismiss = (matches: (key: string) => boolean) => {
    closeToasts(matches);
    closeNotifications(matches);
    dismissUnread(matches);
  };
  const dismissThread = (ref: ScopedThreadRef) => {
    const key = threadKey(ref);
    const matches = (candidate: string) => candidate === key;
    closeToasts(matches);
    delivery.dismissThread(ref);
    dismissUnread(matches);
  };

  // Native delivery may retain its fallback until the thread is opened. Keep only display data.
  const present = ({ ref, kind, status, title, body, plan }: NotificationContent) => {
    const key = threadKey(ref);
    const { environmentId } = ref;
    const { notificationMode: mode, inAppNotificationsEnabled } = getClientSettings();
    if (hasNotificationSound(mode)) {
      void playNotificationSound(kind, () =>
        hasNotificationSound(getClientSettings().notificationMode),
      );
    }
    const source =
      registry
        .get(environmentSummaries.identitiesAtom)
        .find((identity) => identity.environmentId === environmentId)?.label ?? environmentId;
    const openLabel = m(msg("Open thread"));
    const showCard = () => {
      if (!getClientSettings().inAppNotificationsEnabled || key === focusedKey()) return;
      const toastId: ToastId = toastManager.add({
        onRemove: (): void => forgetToast(key, toastId),
        timeout: 0,
        type: kind === "completion" ? "success" : status === "failed" ? "error" : "warning",
        title,
        description: body,
        data: {
          hideCopyButton: true,
          dismissAfterVisibleMs: VISIBLE_DURATION_MS,
          actionLayout: "stacked-end",
          actionVariant: "secondary",
          source,
          kind: kind === "completion" ? (plan ? "plan" : "completion") : status,
          leadingIcon:
            kind === "completion" && plan ? (
              <ClipboardCheckIcon />
            ) : kind === "completion" ? (
              <CircleCheckIcon />
            ) : status === "approval" ? (
              <ShieldQuestionIcon />
            ) : status === "limited" || status === "failed" ? (
              <CircleAlertIcon />
            ) : (
              <MessageCircleQuestionIcon />
            ),
        },
        actionProps: {
          children: openLabel,
          onClick: () => {
            toastManager.close(toastId);
            forgetToast(key, toastId);
            void router.navigate({
              to: "/$environmentId/$threadId",
              params: ref,
            });
          },
        },
      });
      const ids = openToasts.get(key);
      if (ids) ids.add(toastId);
      else openToasts.set(key, new Set([toastId]));
    };
    if (document.visibilityState === "visible" && document.hasFocus()) {
      if (inAppNotificationsEnabled) showCard();
      return;
    }
    if (hasDesktopNotifications(mode)) {
      delivery.show({
        ref,
        title,
        body,
        source,
        openLabel,
        completion: kind === "completion",
        fallback: showCard,
      });
    }
  };

  return { present, dismiss, dismissThread, closeNotifications, dispose: delivery.dispose };
}
