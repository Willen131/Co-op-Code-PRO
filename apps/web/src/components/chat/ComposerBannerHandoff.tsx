import type { HandoffEndpoints } from "@coop-code/client-runtime/handoff";
import { ProviderDriverKind, type ProviderInstanceId } from "@coop-code/contracts";
import { msg } from "gt-react";
import { ArrowRightIcon, ArrowRightLeftIcon } from "lucide-react";

import { m, type MessageResolver } from "../../i18n/messages";
import { cn } from "~/lib/utils";
import { shouldShowInstanceBadge, type ProviderInstanceEntry } from "../../providerInstances";
import type { ComposerBannerStackItem } from "./ComposerBannerStack";
import { ProviderInstanceIcon, providerTextColor } from "./ProviderInstanceIcon";
import { getTriggerDisplayModelName } from "./providerIconUtils";

const PENDING_HANDOFF_BANNER_ID = "pending-handoff";

function PendingHandoffEndpoint(props: {
  readonly entries: ReadonlyArray<ProviderInstanceEntry>;
  readonly instanceId: ProviderInstanceId;
  readonly model?: string | undefined;
}) {
  const entry = props.entries.find((candidate) => candidate.instanceId === props.instanceId);
  const showBadge = entry !== undefined && shouldShowInstanceBadge(entry, props.entries);
  const model = props.model?.trim();
  const providerModel =
    model === undefined || model.length === 0
      ? undefined
      : entry?.models.find((candidate) => candidate.slug === model);
  const label =
    providerModel !== undefined
      ? getTriggerDisplayModelName(providerModel, entry?.driverKind)
      : model !== undefined && model.length > 0
        ? model
        : (entry?.displayName ?? props.instanceId);
  const labelColor = providerTextColor(
    entry?.driverKind ?? ProviderDriverKind.make(props.instanceId),
  );
  return (
    <span className="inline-flex min-w-0 items-center gap-1 align-middle">
      <ProviderInstanceIcon
        driverKind={entry?.driverKind ?? ProviderDriverKind.make(props.instanceId)}
        displayName={entry?.displayName ?? props.instanceId}
        accentColor={entry?.accentColor}
        acpRegistryAgentId={entry?.acpRegistryAgentId}
        acpRegistryIconUrl={entry?.acpRegistryIconUrl}
        showBadge={showBadge}
        size="compact"
        iconClassName={cn(showBadge && "opacity-60")}
        indicatorBackground="var(--subcard)"
      />
      <span className={cn("truncate font-medium", labelColor.className)} style={labelColor.style}>
        {label}
      </span>
    </span>
  );
}

/** Always-visible pre-send banner previewing a cross-provider context handoff above the composer. */
export function pendingHandoffBannerItem(
  input: {
    readonly endpoints: HandoffEndpoints;
    readonly entries: ReadonlyArray<ProviderInstanceEntry>;
  },
  resolve: MessageResolver = m,
): ComposerBannerStackItem {
  const { from, to } = input.endpoints;
  return {
    id: PENDING_HANDOFF_BANNER_ID,
    variant: "info",
    icon: <ArrowRightLeftIcon />,
    title: resolve(msg("Context handoff pending")),
    description: (
      <span
        data-slot="pending-handoff-endpoints"
        className="inline-flex min-w-0 items-center gap-1.5 align-middle"
      >
        {from.map((endpoint, index) => (
          <span
            key={`${endpoint.instanceId}:${endpoint.model ?? ""}`}
            className="inline-flex min-w-0 items-center"
          >
            <PendingHandoffEndpoint
              entries={input.entries}
              instanceId={endpoint.instanceId}
              model={endpoint.model}
            />
            {index < from.length - 1 ? (
              <span aria-hidden="true" className="ml-0.5">
                ,
              </span>
            ) : null}
          </span>
        ))}
        {from.length > 0 ? <ArrowRightIcon aria-hidden="true" className="size-3 shrink-0" /> : null}
        <PendingHandoffEndpoint
          entries={input.entries}
          instanceId={to.instanceId}
          model={to.model}
        />
      </span>
    ),
  };
}
