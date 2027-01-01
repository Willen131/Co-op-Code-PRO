import { selectableProviderOptionChoices } from "@coop-code/client-runtime/model-traits";
import type {
  ModelSelection,
  ProviderDriverKind,
  ProviderInstanceId,
  ProviderOptionDescriptor,
  ProviderOptionSelection,
  ServerProvider,
  ServerProviderModel,
  UnifiedSettings,
} from "@coop-code/contracts";
import {
  getProviderOptionDescriptors,
  normalizeCustomModelSlug,
  normalizeModelSlug,
  resolveSelectableModel,
  withLegacyUltracodeEffort,
} from "@coop-code/shared/model";

import {
  getProviderModelCapabilities,
  keepsUnavailableModelOptions,
  readInstanceCustomModels,
} from "../../providerModels";
import {
  reconcileThoughtLevel,
  resolveAntigravitySelection,
  withUnprobedAntigravityLevel,
} from "../../acpModelSelection";

export type StickyOptionsByModelByProvider = Partial<
  Record<ProviderInstanceId, Partial<Record<string, ReadonlyArray<ProviderOptionSelection>>>>
>;

type CustomModelSettings = Pick<UnifiedSettings, "providerInstances">;

function modelsWithSettingsCustomCapabilities(
  models: ReadonlyArray<ServerProviderModel>,
  settings: CustomModelSettings,
  instanceId: ProviderInstanceId,
  provider: ProviderDriverKind,
  model: string,
): ReadonlyArray<ServerProviderModel> {
  if (resolveSelectableModel(provider, model, models) !== null) {
    return models;
  }
  const customModel = readInstanceCustomModels(settings, instanceId, provider).find(
    (entry) => entry.slug === model && entry.capabilities !== null,
  );
  if (!customModel || customModel.capabilities === null) {
    return models;
  }
  return [
    ...models,
    {
      slug: customModel.slug,
      name: customModel.name,
      isCustom: true,
      capabilities: customModel.capabilities,
    },
  ];
}

export function isUnavailableRuntimeCatalogModel(
  provider: ProviderDriverKind,
  model: string | null | undefined,
  models: ReadonlyArray<ServerProviderModel>,
): boolean {
  if (!normalizeCustomModelSlug(model) || !keepsUnavailableModelOptions(provider, model)) {
    return false;
  }
  return resolveSelectableModel(provider, model, models) === null;
}

const MAX_FREE_OPTION_VALUE_BYTES = 128;
const UTF8_ENCODER = new TextEncoder();

function isSafeFreeSelectValue(value: string): boolean {
  if (value.length === 0 || value.startsWith("-")) {
    return false;
  }
  if (UTF8_ENCODER.encode(value).byteLength > MAX_FREE_OPTION_VALUE_BYTES) {
    return false;
  }
  for (let index = 0; index < value.length; index++) {
    const code = value.charCodeAt(index);
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return false;
    }
  }
  return true;
}

function isKnownPromptInjectedOption(option: ProviderOptionSelection): boolean {
  return (
    option.id === "effort" &&
    typeof option.value === "string" &&
    option.value.trim().toLowerCase() === "ultrathink"
  );
}

export function sanitizeProviderOptionSelectionsForDescriptors(input: {
  readonly descriptors: ReadonlyArray<ProviderOptionDescriptor>;
  readonly modelOptions: ReadonlyArray<ProviderOptionSelection> | null | undefined;
  readonly provider?: ProviderDriverKind;
}): Array<ProviderOptionSelection> | undefined {
  if (!input.modelOptions || input.modelOptions.length === 0 || input.descriptors.length === 0) {
    return undefined;
  }
  const migrated = withLegacyUltracodeEffort(
    input.descriptors,
    reconcileThoughtLevel(input.modelOptions, input.descriptors, false, input.provider) ?? [],
  );
  const sanitized: Array<ProviderOptionSelection> = [];
  for (const descriptor of input.descriptors) {
    const selection = migrated.find((candidate) => candidate.id === descriptor.id);
    if (!selection) {
      continue;
    }
    if (descriptor.type === "boolean") {
      if (typeof selection.value === "boolean") {
        sanitized.push({ id: descriptor.id, value: selection.value });
      }
      continue;
    }
    if (typeof selection.value !== "string") {
      continue;
    }
    const trimmed = selection.value.trim();
    if (trimmed.length === 0) {
      continue;
    }
    if (descriptor.promptInjectedValues?.some((candidate) => candidate.trim() === trimmed)) {
      continue;
    }
    if (
      (descriptor.options.length === 0 && isSafeFreeSelectValue(trimmed)) ||
      selectableProviderOptionChoices(descriptor).some((choice) => choice.id === trimmed)
    ) {
      sanitized.push({ id: descriptor.id, value: trimmed });
    }
  }
  return sanitized.length > 0 ? sanitized : undefined;
}

export function sanitizeModelOptionsForTarget(input: {
  readonly provider: ProviderDriverKind;
  readonly instanceId: ProviderInstanceId;
  readonly model: string;
  readonly models: ReadonlyArray<ServerProviderModel>;
  readonly settings: CustomModelSettings;
  readonly modelOptions: ReadonlyArray<ProviderOptionSelection> | null | undefined;
  readonly includePlanAgent?: boolean | undefined;
}): Array<ProviderOptionSelection> | undefined {
  if (!input.modelOptions || input.modelOptions.length === 0) {
    return undefined;
  }
  const effectiveModels = modelsWithSettingsCustomCapabilities(
    input.models,
    input.settings,
    input.instanceId,
    input.provider,
    input.model,
  );
  if (isUnavailableRuntimeCatalogModel(input.provider, input.model, effectiveModels)) {
    const preserved = input.modelOptions
      .filter(
        (option) =>
          !isKnownPromptInjectedOption(option) &&
          (input.includePlanAgent || option.id !== "agent" || option.value !== "plan"),
      )
      .map((option) => ({ ...option }));
    return preserved.length > 0 ? preserved : undefined;
  }
  const caps = getProviderModelCapabilities(
    effectiveModels,
    input.model,
    input.provider,
    input.includePlanAgent,
  );
  const descriptors = getProviderOptionDescriptors({ caps });
  const validated = sanitizeProviderOptionSelectionsForDescriptors({
    descriptors,
    modelOptions: input.modelOptions,
    provider: input.provider,
  });
  if (input.provider !== "antigravity") return validated;
  return withUnprobedAntigravityLevel(
    input.provider,
    effectiveModels.find((row) => row.slug === input.model),
    input.modelOptions,
    validated,
  );
}

function modelMatchesTarget(input: {
  readonly candidateModel: string;
  readonly targetModel: string;
  readonly provider: ProviderDriverKind;
  readonly customSlugSet: ReadonlySet<string>;
  readonly catalogSlugSet: ReadonlySet<string>;
  readonly targetModelEntry: ServerProviderModel | undefined;
  readonly targetIsCustom: boolean;
}): boolean {
  if (input.candidateModel === input.targetModel) {
    return true;
  }
  if (
    input.customSlugSet.has(input.candidateModel) ||
    input.catalogSlugSet.has(input.candidateModel)
  ) {
    return false;
  }
  if (
    input.targetModelEntry?.aliases?.some(
      (alias) => alias.toLowerCase() === input.candidateModel.toLowerCase(),
    )
  ) {
    return true;
  }
  return (
    !input.targetIsCustom &&
    normalizeModelSlug(input.candidateModel, input.provider) === input.targetModel
  );
}

function findRememberedModelOptions(input: {
  readonly stickyOptionsByModelByProvider: StickyOptionsByModelByProvider;
  readonly instanceId: ProviderInstanceId;
  readonly model: string;
  readonly provider: ProviderDriverKind;
  readonly models: ReadonlyArray<ServerProviderModel>;
  readonly settings: CustomModelSettings;
}): ReadonlyArray<ProviderOptionSelection> | undefined {
  const optionsByModel = input.stickyOptionsByModelByProvider[input.instanceId];
  if (!optionsByModel) {
    return undefined;
  }
  const direct = Object.hasOwn(optionsByModel, input.model)
    ? optionsByModel[input.model]
    : undefined;
  if (direct !== undefined && direct.length > 0) {
    return direct;
  }
  const customModels = readInstanceCustomModels(input.settings, input.instanceId, input.provider);
  const customSlugSet = new Set([
    ...customModels.map((entry) => entry.slug),
    ...input.models.filter((entry) => entry.isCustom).map((entry) => entry.slug),
  ]);
  const catalogSlugSet = new Set(input.models.map((entry) => entry.slug));
  const targetModelEntry = input.models.find((entry) => entry.slug === input.model);
  const targetIsCustom = targetModelEntry?.isCustom === true || customSlugSet.has(input.model);

  for (const [storedModel, storedOptions] of Object.entries(optionsByModel)) {
    if (!storedOptions || storedOptions.length === 0 || storedModel === input.model) {
      continue;
    }
    if (
      modelMatchesTarget({
        candidateModel: storedModel,
        targetModel: input.model,
        provider: input.provider,
        customSlugSet,
        catalogSlugSet,
        targetModelEntry,
        targetIsCustom,
      })
    ) {
      return storedOptions;
    }
  }
  return undefined;
}

export function resolveNextModelPickOptions(input: {
  readonly instanceId: ProviderInstanceId;
  readonly model: string;
  readonly providerEntry: ServerProvider | undefined;
  readonly settings: CustomModelSettings;
  readonly stickyOptionsByModelByProvider: StickyOptionsByModelByProvider;
  readonly threadSelection: ModelSelection;
  readonly shownSelection?: ModelSelection | null | undefined;
  readonly includePlanAgent?: boolean | undefined;
}): Array<ProviderOptionSelection> | undefined {
  const entry = input.providerEntry;
  if (!entry) {
    return undefined;
  }
  const provider = entry.driver;
  const models = entry.models;
  const customModels = readInstanceCustomModels(input.settings, input.instanceId, provider);
  const customSlugSet = new Set([
    ...customModels.map((item) => item.slug),
    ...models.filter((item) => item.isCustom).map((item) => item.slug),
  ]);
  const catalogSlugSet = new Set(models.map((item) => item.slug));
  const targetModelEntry = models.find((item) => item.slug === input.model);
  const targetIsCustom = targetModelEntry?.isCustom === true || customSlugSet.has(input.model);

  const selectionMatchesTarget = (selection: ModelSelection | null | undefined): boolean =>
    selection !== null &&
    selection !== undefined &&
    selection.instanceId === input.instanceId &&
    modelMatchesTarget({
      candidateModel: selection.model,
      targetModel: input.model,
      provider,
      customSlugSet,
      catalogSlugSet,
      targetModelEntry,
      targetIsCustom,
    });

  const sanitize = (
    modelOptions: ReadonlyArray<ProviderOptionSelection> | null | undefined,
  ): Array<ProviderOptionSelection> | undefined =>
    sanitizeModelOptionsForTarget({
      provider,
      instanceId: input.instanceId,
      model: input.model,
      models,
      settings: input.settings,
      modelOptions,
      includePlanAgent: input.includePlanAgent,
    });

  const shown = input.shownSelection && resolveAntigravitySelection(input.shownSelection, [entry]);
  if (selectionMatchesTarget(shown)) {
    const shownOptions = sanitize(shown?.options);
    if (shownOptions !== undefined) {
      return shownOptions;
    }
  }

  const rememberedOptions = findRememberedModelOptions({
    stickyOptionsByModelByProvider: input.stickyOptionsByModelByProvider,
    instanceId: input.instanceId,
    model: input.model,
    provider,
    models,
    settings: input.settings,
  });
  const sanitizedRemembered = sanitize(rememberedOptions);
  if (sanitizedRemembered !== undefined) {
    return sanitizedRemembered;
  }

  const thread = resolveAntigravitySelection(input.threadSelection, [entry]);
  if (selectionMatchesTarget(thread)) {
    // A legacy catalog can identify the model but have no capability data at all.
    // Canonicalizing an alias must not erase the thread's own saved options.
    if (
      targetModelEntry?.capabilities === null &&
      targetModelEntry.capabilitiesProbed === undefined
    ) {
      const preserved = thread.options
        ?.filter((option) => !isKnownPromptInjectedOption(option))
        .map((option) => ({ ...option }));
      return preserved && preserved.length > 0 ? preserved : undefined;
    }
    return sanitize(thread.options);
  }

  return undefined;
}
