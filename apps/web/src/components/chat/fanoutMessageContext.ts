import type { OrchestrationMessageContext } from "@coop-code/contracts";

/** Fan-out already has an explicit destination on each dispatch. */
export function fanoutMessageContext(
  shared: OrchestrationMessageContext | undefined,
  supportsVision: boolean,
  hasImages: boolean,
): OrchestrationMessageContext | undefined {
  const offload = hasImages && (!supportsVision || shared?.visionOffloadedForMain === true);
  if (!shared)
    return offload ? { version: 1, records: [], visionOffloadedForMain: true } : undefined;
  const { oneOffModelSelection: _oneOff, visionOffloadedForMain: _vision, ...base } = shared;
  return offload ? { ...base, visionOffloadedForMain: true } : base;
}
