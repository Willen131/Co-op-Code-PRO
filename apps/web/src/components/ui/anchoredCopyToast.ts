import type { RefObject } from "react";
import { msg } from "gt-react";

import { m } from "~/i18n/messages";
import { anchoredToastManager } from "./toast";

export const ANCHORED_COPY_TOAST_TIMEOUT_MS = 1000;

export function showAnchoredCopyErrorToast(ref: RefObject<HTMLButtonElement | null>, error: Error) {
  if (!ref.current) return;
  const description = error.message.trim();
  anchoredToastManager.add({
    type: "error",
    timeout: 2400,
    positionerProps: {
      anchor: ref.current,
      sideOffset: 6,
    },
    title: m(msg("Failed to copy")),
    description: description || undefined,
    data: {
      tooltipStyle: description.length === 0,
      hideCopyButton: true,
    },
  });
}
