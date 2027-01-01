import type { ModelSwitchChange } from "@coop-code/client-runtime/handoff";
import type { OrchestrationV2ModelSwitch, ServerProvider } from "@coop-code/contracts";
import { msg } from "gt-react";
import { ArrowRightLeftIcon } from "lucide-react";

import { m, type MessageResolver } from "../../i18n/messages";
import type { ComposerBannerStackItem } from "./ComposerBannerStack";
import { formatModelSwitch } from "./modelSwitch";

const PENDING_MODEL_SWITCH_BANNER_ID = "pending-model-switch";

/** Lightweight pre-send banner previewing a same-provider model or reasoning effort change. */
export function pendingModelSwitchBannerItem(
  input: {
    readonly modelSwitch: OrchestrationV2ModelSwitch;
    readonly providers: ReadonlyArray<ServerProvider>;
    readonly change?: ModelSwitchChange | null | undefined;
  },
  resolve: MessageResolver = m,
): ComposerBannerStackItem | null {
  const formatted = formatModelSwitch(input.modelSwitch, input.providers, input.change);
  if (formatted === null) return null;
  const scopeLabel = formatted.change.modelChanged
    ? resolve(msg("Model"))
    : resolve(msg("Reasoning effort"));
  return {
    id: PENDING_MODEL_SWITCH_BANNER_ID,
    variant: "info",
    icon: <ArrowRightLeftIcon />,
    title: `${resolve(msg("Next turn"))} · ${scopeLabel}`,
    description: <span data-slot="pending-model-switch-transition">{formatted.transition}</span>,
  };
}
