import {
  deriveAvailableInstanceId,
  deriveInstanceId,
} from "@coop-code/client-runtime/provider-instance-ids";
import {
  isManagedDriverAllowed,
  ProviderDriverKind,
  type ManagedPolicySummary,
} from "@coop-code/contracts";
import type { ProviderClientDefinition } from "@coop-code/provider-core/client";
import { msg } from "gt-react";

import {
  CURATED_ACP_PRESETS,
  getNativeDriverCategories,
  getNativeDriverSearchKeywords,
  providerClients,
  type CuratedAcpPreset,
  type ProviderCatalogCategory,
} from "./providerDriverMeta";

export type ProviderWizardCategoryTab = "recommended" | "all" | "domestic" | "global" | "community";

export type ProviderCatalogOption =
  | {
      readonly kind: "driver";
      readonly key: `driver:${string}`;
      readonly label: string;
      readonly badgeLabel?: string | undefined;
      readonly categories: ReadonlyArray<ProviderCatalogCategory>;
      readonly searchKeywords: ReadonlyArray<string>;
      readonly definition: ProviderClientDefinition;
    }
  | {
      readonly kind: "acpPreset";
      readonly key: `preset:${string}`;
      readonly label: string;
      readonly categories: ReadonlyArray<ProviderCatalogCategory>;
      readonly searchKeywords: ReadonlyArray<string>;
      readonly preset: CuratedAcpPreset;
    };

export type WizardNavigation =
  | { readonly kind: "navigate"; readonly step: number }
  | { readonly kind: "blocked"; readonly step: number; readonly error: string };

const IDENTITY_STEP = 1;
const ACP_REGISTRY_IDENTITY_STEP = 1;

const PROVIDER_STEP = msg("Provider", { $context: "wizard step" });
const IDENTITY_STEP_LABEL = msg("Identity", { $context: "wizard step" });

export const ADD_PROVIDER_WIZARD_STEPS = [
  PROVIDER_STEP,
  IDENTITY_STEP_LABEL,
  msg("Config", { $context: "wizard step" }),
] as const;
export const ACP_REGISTRY_WIZARD_STEPS = [
  PROVIDER_STEP,
  IDENTITY_STEP_LABEL,
  msg("Sign in", { $context: "wizard step" }),
] as const;
export const LOCAL_ACP_WIZARD_STEPS = [PROVIDER_STEP, IDENTITY_STEP_LABEL] as const;

export interface ProviderIdentityDraft {
  readonly label: string;
  readonly accentColor: string;
  readonly instanceIdOverride: string | null;
}

const EMPTY_PROVIDER_IDENTITY_DRAFT: ProviderIdentityDraft = {
  label: "",
  accentColor: "",
  instanceIdOverride: null,
};

export function getProviderIdentityDraft(
  drafts: Readonly<Record<string, ProviderIdentityDraft>>,
  driver: string,
): ProviderIdentityDraft {
  return drafts[driver] ?? EMPTY_PROVIDER_IDENTITY_DRAFT;
}

export function updateProviderIdentityDraft(
  drafts: Readonly<Record<string, ProviderIdentityDraft>>,
  driver: string,
  update: Partial<ProviderIdentityDraft>,
): Record<string, ProviderIdentityDraft> {
  return {
    ...drafts,
    [driver]: { ...getProviderIdentityDraft(drafts, driver), ...update },
  };
}

export function isConfiguredAcpRegistryAgent(
  instances: Readonly<Record<string, { readonly driver: string; readonly config?: unknown }>>,
  agentId: string,
): boolean {
  return Object.values(instances).some((instance) => {
    if (
      instance.driver !== "acpRegistry" ||
      !instance.config ||
      typeof instance.config !== "object"
    ) {
      return false;
    }
    const config = instance.config as Record<string, unknown>;
    return config.source !== "local" && config.agentId === agentId;
  });
}

export function resolveWizardNavigation(
  currentStep: number,
  requestedStep: number,
  stepCount: number,
  validation: {
    readonly instanceIdError: string | null;
    readonly identityStep?: number;
    readonly prerequisite?: {
      readonly step: number;
      readonly error: string | null;
    };
  },
): WizardNavigation {
  const lastStep = Math.max(0, stepCount - 1);
  const targetStep = Math.max(0, Math.min(lastStep, requestedStep));
  const identityStep = validation.identityStep ?? IDENTITY_STEP;
  const prerequisite = validation.prerequisite;

  if (prerequisite?.error && currentStep <= prerequisite.step && targetStep > prerequisite.step) {
    return {
      kind: "blocked",
      step: Math.min(prerequisite.step, lastStep),
      error: prerequisite.error,
    };
  }

  const movesForwardPastIdentity = currentStep <= identityStep && targetStep > identityStep;

  if (movesForwardPastIdentity && validation.instanceIdError !== null) {
    return {
      kind: "blocked",
      step: Math.min(identityStep, lastStep),
      error: validation.instanceIdError,
    };
  }

  return { kind: "navigate", step: targetStep };
}

export function resolveAcpRegistryWizardNavigation(
  currentStep: number,
  requestedStep: number,
  validation: {
    readonly instanceIdError: string | null;
    readonly selectionError: string | null;
  },
): WizardNavigation {
  return resolveWizardNavigation(currentStep, requestedStep, ACP_REGISTRY_WIZARD_STEPS.length, {
    instanceIdError: validation.instanceIdError,
    identityStep: ACP_REGISTRY_IDENTITY_STEP,
    prerequisite: { step: 0, error: validation.selectionError },
  });
}

const ACP_REGISTRY_DRIVER = ProviderDriverKind.make("acpRegistry");

export function buildProviderCatalogOptions(
  managedPolicy: ManagedPolicySummary | null | undefined,
): ReadonlyArray<ProviderCatalogOption> {
  const policy = managedPolicy ?? undefined;
  const nativeDrivers = providerClients.definitions
    .filter(
      (definition) =>
        definition.driverKind !== ACP_REGISTRY_DRIVER &&
        isManagedDriverAllowed(policy, definition.driverKind),
    )
    .map((definition) => ({
      kind: "driver" as const,
      key: `driver:${definition.driverKind}` as const,
      label: definition.label,
      badgeLabel: definition.badgeLabel,
      categories: getNativeDriverCategories(definition.driverKind),
      searchKeywords: getNativeDriverSearchKeywords(definition.driverKind),
      definition,
    }));

  const acpAllowed = isManagedDriverAllowed(policy, ACP_REGISTRY_DRIVER);
  const presetOptions: ReadonlyArray<ProviderCatalogOption> = acpAllowed
    ? CURATED_ACP_PRESETS.map((preset) => ({
        kind: "acpPreset",
        key: `preset:${preset.agentId}`,
        label: preset.label,
        categories: preset.categories,
        searchKeywords: [preset.agentId, preset.subtitle, ...preset.searchKeywords],
        preset,
      }))
    : [];

  const primaryNative = nativeDrivers.filter((item) => item.definition.featured !== false);
  const secondaryNative = nativeDrivers.filter((item) => item.definition.featured === false);

  return [...primaryNative, ...presetOptions, ...secondaryNative];
}

export function filterProviderCatalogOptions(
  options: ReadonlyArray<ProviderCatalogOption>,
  tab: Exclude<ProviderWizardCategoryTab, "community">,
  query: string,
): ReadonlyArray<ProviderCatalogOption> {
  const normalizedQuery = query.trim().toLowerCase();
  if (normalizedQuery.length > 0) {
    return options.filter((option) => {
      if (option.label.toLowerCase().includes(normalizedQuery)) return true;
      return option.searchKeywords.some((keyword) =>
        keyword.toLowerCase().includes(normalizedQuery),
      );
    });
  }
  if (tab === "all") return options;
  return options.filter((option) => option.categories.includes(tab));
}

export function deriveCuratedPresetInstanceId(
  preset: CuratedAcpPreset,
  label: string,
  existingIds: ReadonlySet<string>,
): string {
  return deriveAvailableInstanceId(
    (candidateLabel) => {
      const trimmed = candidateLabel.trim();
      if (!trimmed || trimmed === preset.label) {
        return preset.defaultInstanceBaseId;
      }
      return deriveInstanceId(preset.defaultInstanceBaseId, trimmed);
    },
    label,
    existingIds,
  );
}
