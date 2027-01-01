import {
  resolveModelSwitchChange,
  type ModelSwitchChange,
} from "@coop-code/client-runtime/handoff";
import type {
  ModelSelection,
  OrchestrationV2ModelSwitch,
  ServerProvider,
} from "@coop-code/contracts";

import { getTriggerDisplayModelName } from "./providerIconUtils";

interface FormattedModelSwitch {
  readonly change: ModelSwitchChange;
  readonly fromLabel: string;
  readonly toLabel: string;
  /** Shared transition text rendered both pre-send and on committed user turns. */
  readonly transition: string;
}

function describeModelSwitchEndpoint(
  selection: ModelSelection,
  providers: ReadonlyArray<ServerProvider>,
  includeModel: boolean,
  effort: string | undefined,
): string {
  const provider = providers.find((candidate) => candidate.instanceId === selection.instanceId);
  const model = provider?.models.find((candidate) => candidate.slug === selection.model);
  const modelName = model ? getTriggerDisplayModelName(model, provider?.driver) : selection.model;
  return [includeModel ? modelName : null, effort].filter(Boolean).join(" ");
}

/** Formats a same-harness model or effort switch for both pre-send notices and timeline dividers. */
export function formatModelSwitch(
  modelSwitch: OrchestrationV2ModelSwitch,
  providers: ReadonlyArray<ServerProvider>,
  precomputedChange?: ModelSwitchChange | null,
): FormattedModelSwitch | null {
  const change =
    precomputedChange === undefined
      ? resolveModelSwitchChange(modelSwitch, providers)
      : precomputedChange;
  if (change === null) return null;
  const fromLabel = describeModelSwitchEndpoint(
    modelSwitch.from,
    providers,
    change.modelChanged,
    change.effort?.from,
  );
  const toLabel = describeModelSwitchEndpoint(
    modelSwitch.to,
    providers,
    change.modelChanged,
    change.effort?.to,
  );
  return {
    change,
    fromLabel,
    toLabel,
    transition: `${fromLabel} → ${toLabel}`,
  };
}
