import { selectableProviderOptionChoices } from "@coop-code/client-runtime/model-traits";
import type {
  ModelSelection,
  ProviderDriverKind,
  ProviderOptionDescriptor,
  ProviderOptionSelection,
  ServerProvider,
  ServerProviderModel,
} from "@coop-code/contracts";
import { createModelSelection, resolveSelectableModel } from "@coop-code/shared/model";

const THOUGHT_LEVELS = ["minimal", "low", "medium", "high", "xhigh", "max"];

function reasoningKey(item: { readonly id: string }) {
  return item.id === "thought_level" || item.id === "effort";
}

/** A default can be higher than the requested level. Follow ACP's descending retries. */
export function reconcileThoughtLevel(
  options: ReadonlyArray<ProviderOptionSelection> | undefined,
  descriptors: ReadonlyArray<ProviderOptionDescriptor> | undefined,
  probed = false,
  driver?: ProviderDriverKind,
): ReadonlyArray<ProviderOptionSelection> | undefined {
  const selected =
    options?.find((option) => option.id === "thought_level") ??
    (driver === "antigravity" ? options?.find(reasoningKey) : undefined);
  if (!options || !selected) return options;
  const descriptor =
    descriptors?.find((item) => item.id === selected.id) ??
    (driver === "antigravity" ? descriptors?.find(reasoningKey) : undefined);
  if (!descriptor && !probed) return options;
  let replacement: string | undefined;
  if (descriptor?.type === "select" && typeof selected.value === "string") {
    const choices = selectableProviderOptionChoices(descriptor);
    if (descriptor.options.length === 0 || choices.some((choice) => choice.id === selected.value)) {
      if (descriptor.id === selected.id) return options;
      replacement = selected.value;
    } else {
      const rank = THOUGHT_LEVELS.indexOf(selected.value);
      replacement = THOUGHT_LEVELS.findLast(
        (level, index) => index < rank && choices.some((choice) => choice.id === level),
      );
    }
  }
  const next = options.flatMap((option) => {
    if (option.id !== selected.id) return [option];
    if (!descriptor || replacement === undefined) return [];
    if (descriptor.id !== selected.id && options.some((item) => item.id === descriptor.id))
      return [];
    return [{ id: descriptor.id, value: replacement }];
  });
  return next.length === 0 ? undefined : next;
}

// A saved agy id may predate the catalog's grouping by base model. Exact rows always win.
export function resolveAntigravitySelection(
  selection: ModelSelection,
  providers: ReadonlyArray<ServerProvider>,
): ModelSelection {
  const provider = providers.find((item) => item.instanceId === selection.instanceId);
  if (provider?.driver !== "antigravity") return selection;
  const { model, instanceId } = selection;
  const exact = resolveSelectableModel(provider.driver, model, provider.models);
  const separator = model.lastIndexOf("-");
  const level = model.slice(separator + 1);
  const inline = !exact && separator > 0 && THOUGHT_LEVELS.includes(level);
  const slug = inline ? model.slice(0, separator) : exact;
  const row = provider.models.find((candidate) => candidate.slug === slug);
  if (!row || row.isCustom || row.slug === "default" || row.slug === "antigravity-default")
    return selection;
  const descriptors = row.capabilities?.optionDescriptors;
  if (inline && row.capabilitiesProbed === true && !descriptors?.some(reasoningKey))
    return selection;
  const options = inline
    ? [
        ...(selection.options ?? []).filter((item) => !reasoningKey(item)),
        { id: "thought_level", value: level },
      ]
    : selection.options;
  const resolved = reconcileThoughtLevel(
    options,
    descriptors,
    row.capabilitiesProbed,
    provider.driver,
  );
  return !inline && resolved === selection.options
    ? selection
    : createModelSelection(instanceId, inline ? row.slug : model, resolved);
}

// A session can advertise other controls before it learns a model's reasoning choices.
export function withUnprobedAntigravityLevel(
  provider: ProviderDriverKind,
  row: ServerProviderModel | undefined,
  options: ReadonlyArray<ProviderOptionSelection> | undefined,
  validated: ProviderOptionSelection[] | undefined,
) {
  if (
    provider !== "antigravity" ||
    !row ||
    row.isCustom ||
    row.capabilitiesProbed === true ||
    (row.capabilitiesProbed === undefined && row.capabilities?.optionDescriptors) ||
    row.capabilities?.optionDescriptors?.some(reasoningKey)
  )
    return validated;
  const level = options?.find(
    (item) =>
      reasoningKey(item) && typeof item.value === "string" && THOUGHT_LEVELS.includes(item.value),
  );
  return level ? [...(validated ?? []), level] : validated;
}
