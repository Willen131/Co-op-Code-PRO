import {
  DEFAULT_SERVER_SETTINGS,
  type ModelSelection,
  ProviderInstanceId,
  type ServerProvider,
  type ServerSettings,
  type TextGeneratorConfig,
  type TextGeneratorModel,
  textGeneratorForSelection,
} from "@coop-code/contracts";
import {
  type EffectiveTextGenerationAssignment,
  isModelSelectionProviderEnabled,
  resolveEffectiveTextGenerationAssignment,
  type TextGenerationAssignmentKind,
} from "@coop-code/shared/serverSettings";
import * as Equal from "effect/Equal";

export interface QuickDefaultTextGeneratorCandidate {
  readonly id: ProviderInstanceId;
  readonly config: TextGeneratorConfig;
  readonly model: string;
}

export interface FormattedAssignmentTarget {
  readonly providerLabel: string;
  readonly modelLabel: string;
}

export interface ResolvedTextGenerationAssignmentView extends EffectiveTextGenerationAssignment {
  readonly effectiveTarget: FormattedAssignmentTarget | null;
}

const REVIEW_GUIDE_DRIVERS = new Set(["codex", "claudeAgent"]);

export function pickAutoDefaultModel(
  currentDefaultModel: string,
  models: ReadonlyArray<Pick<TextGeneratorModel, "id">>,
): string {
  if (currentDefaultModel.trim().length > 0) return currentDefaultModel;
  return models[0]?.id ?? "";
}

export function filterReviewGuideProviders(
  settings: Pick<ServerSettings, "textGenerators">,
  providers: ReadonlyArray<ServerProvider>,
): ReadonlyArray<ServerProvider> {
  return providers.filter(
    (provider) =>
      provider.supportsTextGeneration !== false &&
      !Object.hasOwn(settings.textGenerators, provider.instanceId) &&
      REVIEW_GUIDE_DRIVERS.has(provider.driver),
  );
}

export function findQuickDefaultTextGeneratorCandidate(
  settings: ServerSettings,
  providers: ReadonlyArray<ServerProvider>,
): QuickDefaultTextGeneratorCandidate | null {
  let candidate: QuickDefaultTextGeneratorCandidate | null = null;
  for (const [rawId, config] of Object.entries(settings.textGenerators)) {
    if (!config.enabled) continue;
    const model = config.defaultModel?.trim();
    if (!model) continue;
    candidate = { id: ProviderInstanceId.make(rawId), config, model };
    break;
  }
  if (candidate === null) return null;

  const current = settings.textGenerationModelSelection;
  const activeGenerator = textGeneratorForSelection(settings, current.instanceId);
  if (activeGenerator?.enabled === true && current.model.trim().length > 0) {
    return null;
  }

  const defaultAssignment = resolveEffectiveTextGenerationAssignment(settings, "default", {
    providers,
  });
  const isUnconfiguredDefault = Equal.equals(
    current,
    DEFAULT_SERVER_SETTINGS.textGenerationModelSelection,
  );
  if (
    isUnconfiguredDefault ||
    !isModelSelectionProviderEnabled(settings, current) ||
    defaultAssignment.isFallback
  ) {
    return candidate;
  }
  return null;
}

function formatAssignmentTarget(
  selection: ModelSelection | null,
  input: {
    readonly settings: ServerSettings;
    readonly providers: ReadonlyArray<ServerProvider>;
    readonly textGeneratorName: (config: TextGeneratorConfig) => string;
  },
): FormattedAssignmentTarget | null {
  if (selection === null) return null;
  const provider = input.providers.find(
    (candidate) => candidate.instanceId === selection.instanceId,
  );
  const generator = textGeneratorForSelection(input.settings, selection.instanceId);
  const providerLabel = generator
    ? input.textGeneratorName(generator)
    : (provider?.displayName ??
      input.settings.providerInstances[selection.instanceId]?.displayName ??
      selection.instanceId);
  const modelLabel =
    provider?.models.find((candidate) => candidate.slug === selection.model)?.name ??
    selection.model;
  return { providerLabel, modelLabel };
}

export function resolveTextGenerationAssignments(input: {
  readonly settings: ServerSettings;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly textGeneratorName: (config: TextGeneratorConfig) => string;
}): Readonly<Record<TextGenerationAssignmentKind, ResolvedTextGenerationAssignmentView>> {
  const resolveKind = (
    kind: TextGenerationAssignmentKind,
  ): ResolvedTextGenerationAssignmentView => {
    const assignment = resolveEffectiveTextGenerationAssignment(input.settings, kind, {
      providers: input.providers,
    });
    return {
      ...assignment,
      effectiveTarget: formatAssignmentTarget(assignment.effective, input),
    };
  };
  return {
    default: resolveKind("default"),
    sourceControl: resolveKind("sourceControl"),
    reviewGuide: resolveKind("reviewGuide"),
    speechPostProcessing: resolveKind("speechPostProcessing"),
  };
}
