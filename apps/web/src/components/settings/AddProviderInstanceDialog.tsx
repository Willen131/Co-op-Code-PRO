import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import { m as resolveMessage } from "~/i18n/messages";
import { ProviderInstanceIcon } from "../chat/ProviderInstanceIcon";

import { Radio as RadioPrimitive } from "@base-ui/react/radio";
import { CheckIcon, SearchIcon } from "lucide-react";
import { useState } from "react";
import { msg, T, useGT, useMessages, Var } from "gt-react";
import type { MessageResolver } from "../../i18n/messages";
import {
  deriveAvailableInstanceId,
  deriveInstanceId,
} from "@coop-code/client-runtime/provider-instance-ids";
import { squashAtomCommandFailure } from "@coop-code/client-runtime/state/runtime";
import {
  type AcpRegistrySearchAgent,
  AuthProvidersManageScope,
  ProviderInstanceId,
  ProviderDriverKind,
  type EnvironmentId,
  type ProviderInstanceConfig,
  type ProviderInstanceEnvironmentVariable,
  isManagedDriverAllowed,
} from "@coop-code/contracts";

import {
  useEnvironmentSettings,
  usePersistEnvironmentProviderInstanceMutation,
} from "../../hooks/useSettings";

import { cn } from "../../lib/utils";
import { normalizeProviderAccentColor } from "../../providerInstances";
import { managedInstanceLocks, useManagedPolicy } from "../../state/managedPolicy";
import { readEnvironmentScope, useEnvironmentScope } from "../../state/session";
import { Button } from "../ui/button";
import { ChatGptConnectionButton } from "./ChatGptConnectionButton";
import { Dialog } from "../ui/dialog";
import { Badge } from "../ui/badge";
import { Input } from "../ui/input";
import { InputGroup, InputGroupAddon, InputGroupInput } from "../ui/input-group";
import { RadioGroup } from "../ui/radio-group";
import { toastManager } from "../ui/toast";
import { providerClients } from "./providerDriverMeta";
import { ProviderAccentColorPicker } from "./ProviderAccentColorPicker";
import { SettingsGroup } from "./SettingsGroup";
import { SettingsRow } from "./settingsLayout";
import { ProviderSettingsForm, deriveProviderSettingsFields } from "./ProviderSettingsForm";
import { WizardPanel, WizardPopup, WizardHeader, WizardFooter } from "../ui/wizard";
import {
  ADD_PROVIDER_WIZARD_STEPS,
  ACP_REGISTRY_WIZARD_STEPS,
  LOCAL_ACP_WIZARD_STEPS,
  buildProviderCatalogOptions,
  deriveCuratedPresetInstanceId,
  filterProviderCatalogOptions,
  resolveAcpRegistryWizardNavigation,
  resolveWizardNavigation,
  updateProviderIdentityDraft,
  type ProviderCatalogOption,
  type ProviderIdentityDraft,
  type ProviderWizardCategoryTab,
  type WizardNavigation,
} from "./AddProviderInstanceDialog.logic";
import { AddProviderInstanceWizardSteps } from "./AddProviderInstanceWizardSteps";
import { AcpRegistrySearchStep, useAcpRegistrySearch } from "./AcpRegistrySearchStep";
import { ProviderWizardAuthenticationStep } from "./ProviderWizardAuthenticationStep";
import { AntigravityWizardSetupStep } from "./AntigravityWizardSetupStep";
import { readAntigravityAuthMethod } from "./ProviderSetupSection";
import { resolveOfficialAcpRegistryIconUrl } from "./AcpRegistryIcon";
import { AddManagedCodexAccountDialog } from "./CodexSetupSection";
import { MultipleAccountsNote } from "./MultipleAccountsNote";
import {
  nextProviderEnvironmentWithFieldSecret,
  nextProviderEnvironmentWithFieldValue,
  ProviderEnvironmentFieldRow,
  ProviderEnvironmentSection,
  providerEnvironmentWithoutNames,
  readProviderEnvironmentVariable,
} from "./ProviderInstanceCard";
import { useSecretSources } from "./SecretSourceInput";

const INSTANCE_ID_PATTERN = /^[a-zA-Z][a-zA-Z0-9_-]*$/;
const DEFAULT_DRIVER_KIND = ProviderDriverKind.make("codex");
const ACP_REGISTRY_DRIVER_KIND = ProviderDriverKind.make("acpRegistry");
const DEFAULT_DRIVER_OPTION = providerClients.definitions[0]!;
const EMPTY_CONFIG_DRAFT: Record<string, unknown> = {};
const EMPTY_ENVIRONMENT_DRAFT: ReadonlyArray<ProviderInstanceEnvironmentVariable> = [];
const GOOGLE_ACCOUNT_UNUSED_FIELDS = new Set(["apiKey", "gcpProject", "gcpLocation"]);

function validateInstanceId(
  id: string,
  existing: ReadonlySet<string>,
  resolve: MessageResolver,
): string | null {
  if (id.length === 0) return resolve(msg("Instance ID is required."));
  if (id.length > 64) return resolve(msg("Instance ID must be 64 characters or fewer."));
  if (!INSTANCE_ID_PATTERN.test(id)) {
    return resolve(
      msg("Instance ID must start with a letter and use only letters, digits, '-', or '_'."),
    );
  }
  if (existing.has(id)) return resolve(msg("An instance named ''{id}'' already exists.", { id }));
  return null;
}

function ProviderOptionGrid({
  options,
  value,
  disabled,
  onValueChange,
  ...labelProps
}: {
  readonly options: ReadonlyArray<ProviderCatalogOption>;
  readonly value: string;
  readonly disabled: boolean;
  readonly onValueChange: (value: string) => void;
  readonly "aria-label"?: string;
  readonly "aria-labelledby"?: string;
}) {
  return (
    <RadioGroup
      {...labelProps}
      disabled={disabled}
      value={value}
      onValueChange={onValueChange}
      className="grid grid-cols-1 sm:grid-cols-2"
    >
      {options.map((option) => (
        <RadioPrimitive.Root
          key={option.key}
          value={option.key}
          title={option.kind === "acpPreset" ? option.preset.subtitle : undefined}
          className="relative flex cursor-pointer items-center gap-3 rounded-xl border border-hairline bg-subcard px-3 py-3 text-left text-text-muted outline-none transition-[border-color,background-color,box-shadow,scale] duration-150 ease-snappy hover:bg-track not-data-checked:hover:border-border-strong active:scale-99 motion-reduce:transition-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring data-checked:border-transparent data-checked:bg-card data-checked:text-text-primary data-checked:ring-2 data-checked:ring-inset data-checked:ring-emerald-accent data-checked:hover:bg-card"
        >
          <ProviderInstanceIcon
            driverKind={
              option.kind === "driver" ? option.definition.driverKind : ACP_REGISTRY_DRIVER_KIND
            }
            displayName={option.label}
            acpRegistryAgentId={option.kind === "acpPreset" ? option.preset.agentId : undefined}
            acpRegistryIconUrl={option.kind === "acpPreset" ? option.preset.iconUrl : undefined}
            iconClassName="size-4"
          />
          <span className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">
            {option.label}
          </span>
          <RadioPrimitive.Indicator
            className="grid size-5 shrink-0 place-items-center rounded-full bg-primary text-primary-foreground"
            aria-hidden
          >
            <CheckIcon className="size-3.5 shrink-0" />
          </RadioPrimitive.Indicator>
          {option.kind === "driver" && option.badgeLabel ? (
            <Badge variant="warning" size="sm">
              {option.badgeLabel}
            </Badge>
          ) : null}
        </RadioPrimitive.Root>
      ))}
    </RadioGroup>
  );
}

interface AddProviderInstanceDialogProps {
  readonly open: boolean;
  readonly environmentId: EnvironmentId;
  readonly environmentLabel: string;
  readonly onOpenChange: (open: boolean) => void;
  readonly onCreated?: (instanceId: ProviderInstanceId, driver: ProviderDriverKind) => void;
  /** Opens with "Show more" expanded, so the ACP Registry search is in view. */
  readonly showMoreProviders?: boolean;
}

export function AddProviderInstanceDialog({
  open,
  environmentId,
  environmentLabel,
  onOpenChange,
  onCreated,
  showMoreProviders: initialShowMoreProviders = false,
}: AddProviderInstanceDialogProps) {
  const gt = useGT();
  const m = useMessages();
  const settings = useEnvironmentSettings(environmentId);
  const secretSources = useSecretSources(environmentId);
  const persistProviderInstance = usePersistEnvironmentProviderInstanceMutation(environmentId);
  const canManageProviders = useEnvironmentScope(environmentId, AuthProvidersManageScope);

  const [wizardStep, setWizardStep] = useState(0);
  const [addingChatGptAccount, setAddingChatGptAccount] = useState(false);
  // Drivers the administrator's policy leaves out are not offered at all.
  const managedPolicy = useManagedPolicy(environmentId);
  const catalogOptions = buildProviderCatalogOptions(managedPolicy);
  const acpRegistryAllowed = isManagedDriverAllowed(managedPolicy, ACP_REGISTRY_DRIVER_KIND);
  const [categoryTab, setCategoryTab] = useState<ProviderWizardCategoryTab>(() =>
    initialShowMoreProviders && acpRegistryAllowed ? "community" : "recommended",
  );
  const [searchQuery, setSearchQuery] = useState("");
  const [driver, setDriver] = useState<ProviderDriverKind>(() => {
    const firstOption = catalogOptions[0];
    if (firstOption?.kind === "driver") return firstOption.definition.driverKind;
    if (firstOption?.kind === "acpPreset") return ACP_REGISTRY_DRIVER_KIND;
    return acpRegistryAllowed ? ACP_REGISTRY_DRIVER_KIND : DEFAULT_DRIVER_KIND;
  });
  const [selectedPresetId, setSelectedPresetId] = useState<string | null>(() => {
    const firstOption = catalogOptions[0];
    return firstOption?.kind === "acpPreset" ? firstOption.preset.agentId : null;
  });
  const [identityByDriver, setIdentityByDriver] = useState<Record<string, ProviderIdentityDraft>>(
    {},
  );
  const [selectedAcp, setSelectedAcp] = useState<AcpRegistrySearchAgent | null>(null);
  const [localEnvironment, setLocalEnvironment] = useState<
    ReadonlyArray<ProviderInstanceEnvironmentVariable>
  >([]);
  const [environmentByKey, setEnvironmentByKey] = useState<
    Record<string, ReadonlyArray<ProviderInstanceEnvironmentVariable>>
  >({});
  const [isManualAcpConfiguration, setIsManualAcpConfiguration] = useState(false);
  const [configByDriver, setConfigByDriver] = useState<Record<string, Record<string, unknown>>>({});
  const [hasAttemptedSubmit, setHasAttemptedSubmit] = useState(false);
  const [isSaving, setIsSaving] = useState(false);
  const [createdInstanceId, setCreatedInstanceId] = useState<ProviderInstanceId | null>(null);

  // Reserve Codex/Claude default ids because they run before configuration; other unconfigured slots are
  // available.
  const existingIds = new Set([
    "codex",
    "claudeAgent",
    ...Object.keys(settings.providerInstances ?? {}),
  ]);

  const selectedPreset =
    selectedPresetId !== null
      ? (catalogOptions.find(
          (option): option is Extract<ProviderCatalogOption, { kind: "acpPreset" }> =>
            option.kind === "acpPreset" && option.preset.agentId === selectedPresetId,
        )?.preset ?? null)
      : null;
  const driverOption = providerClients.get(driver) ?? DEFAULT_DRIVER_OPTION;
  const isAcpRegistry = driver === ACP_REGISTRY_DRIVER_KIND;
  const isCuratedPreset = selectedPreset !== null;
  const isCommunityAcp = isAcpRegistry && !isCuratedPreset;
  const draftKey = selectedPreset ? `preset:${selectedPreset.agentId}` : driver;
  const filteredCatalogOptions =
    categoryTab === "community"
      ? []
      : filterProviderCatalogOptions(catalogOptions, categoryTab, searchQuery);
  const selectedOptionKey = selectedPreset
    ? `preset:${selectedPreset.agentId}`
    : `driver:${driver}`;
  const showRegistrySearch =
    !createdInstanceId &&
    !addingChatGptAccount &&
    wizardStep === 0 &&
    acpRegistryAllowed &&
    categoryTab === "community" &&
    !(isCommunityAcp && isManualAcpConfiguration);
  const registry = useAcpRegistrySearch(environmentId, showRegistrySearch);
  const isPreparingRegistryAgent = registry.preparingId !== null;
  const defaultLabel = selectedPreset ? selectedPreset.label : driverOption.label;
  const defaultIdentity: ProviderIdentityDraft = {
    label: defaultLabel,
    accentColor: "",
    instanceIdOverride: null,
  };
  const { label, accentColor, instanceIdOverride } = identityByDriver[draftKey] ?? defaultIdentity;
  const instanceId =
    instanceIdOverride ??
    (selectedPreset
      ? deriveCuratedPresetInstanceId(selectedPreset, label, existingIds)
      : deriveAvailableInstanceId(
          (candidateLabel) => {
            if (!candidateLabel.trim() || candidateLabel === driverOption.label) {
              return isAcpRegistry ? `${driver}_custom` : driver;
            }
            return deriveInstanceId(driver, candidateLabel);
          },
          label,
          existingIds,
        ));
  const driverSettingsFields = deriveProviderSettingsFields(driverOption, undefined, m);
  const instanceIdError = validateInstanceId(instanceId, existingIds, m);
  const showInstanceIdError = hasAttemptedSubmit && instanceIdError !== null;
  const identityStep = 1;
  const previewLabel = label.trim() || gt("{provider} Workspace", { provider: defaultLabel });

  const configDraft = configByDriver[draftKey] ?? EMPTY_CONFIG_DRAFT;
  const presetEnvironment = environmentByKey[draftKey] ?? EMPTY_ENVIRONMENT_DRAFT;
  const driverLocks = managedInstanceLocks(managedPolicy, driver, m);
  const isPersonalAntigravity =
    driver === "antigravity" &&
    !driverLocks?.configKeys.has("authMethod") &&
    readAntigravityAuthMethod(configDraft) === "oauth-personal";
  const finishingAntigravity = createdInstanceId !== null && driver === "antigravity";
  const isLocalAcp = isCommunityAcp && isManualAcpConfiguration && configDraft.source === "local";
  const localCommandPath =
    typeof configDraft.commandPath === "string" ? configDraft.commandPath.trim() : "";
  const manualAgentId = typeof configDraft.agentId === "string" ? configDraft.agentId.trim() : "";
  const acpSelectionError = isLocalAcp
    ? localCommandPath.length > 0
      ? null
      : gt("Executable is required.")
    : selectedAcp !== null || (isManualAcpConfiguration && manualAgentId.length > 0)
      ? null
      : gt("Select an ACP or configure one manually.");
  const wizardStepSummaries = selectedPreset
    ? ([selectedPreset.label, previewLabel, null] as const)
    : isCommunityAcp
      ? ([
          isLocalAcp ? gt("Local ACP command") : (selectedAcp?.name ?? (manualAgentId || null)),
          previewLabel,
          null,
        ] as const)
      : ([driverOption.label, previewLabel, null] as const);
  const setConfigDraft = (config: Record<string, unknown> | undefined) => {
    setConfigByDriver((existing) => {
      const next = { ...existing };
      if (config === undefined || Object.keys(config).length === 0) {
        delete next[draftKey];
      } else {
        next[draftKey] = config;
      }
      return next;
    });
  };
  const setPresetEnvironment = (
    nextEnvironment: ReadonlyArray<ProviderInstanceEnvironmentVariable>,
  ) => {
    setEnvironmentByKey((existing) => ({
      ...existing,
      [draftKey]: nextEnvironment,
    }));
  };
  const selectCatalogOption = (value: string) => {
    if (value.startsWith("preset:")) {
      setDriver(ACP_REGISTRY_DRIVER_KIND);
      setSelectedPresetId(value.slice("preset:".length));
      setSelectedAcp(null);
      setIsManualAcpConfiguration(false);
      setHasAttemptedSubmit(false);
      return;
    }
    if (value.startsWith("driver:")) {
      setDriver(ProviderDriverKind.make(value.slice("driver:".length)));
      setSelectedPresetId(null);
      setIsManualAcpConfiguration(false);
      setHasAttemptedSubmit(false);
    }
  };
  const handleCategoryTabChange = (nextTab: ProviderWizardCategoryTab) => {
    setCategoryTab(nextTab);
    setHasAttemptedSubmit(false);
    if (nextTab === "community") {
      setSearchQuery("");
      setSelectedPresetId(null);
      setDriver(ACP_REGISTRY_DRIVER_KIND);
      return;
    }
    const nextOptions = filterProviderCatalogOptions(catalogOptions, nextTab, searchQuery);
    const hasCurrentSelection =
      !isCommunityAcp && nextOptions.some((option) => option.key === selectedOptionKey);
    if (!hasCurrentSelection && nextOptions[0]) {
      selectCatalogOption(nextOptions[0].key);
    }
  };
  const setIdentityDraft = (update: Partial<ProviderIdentityDraft>) => {
    setIdentityByDriver((existing) => ({
      ...existing,
      [draftKey]: { ...(existing[draftKey] ?? defaultIdentity), ...update },
    }));
  };

  const applyWizardNavigation = (navigation: WizardNavigation) => {
    if (isSaving || isPreparingRegistryAgent || createdInstanceId) return;
    if (navigation.kind === "blocked") {
      setHasAttemptedSubmit(true);
    }
    if (isCommunityAcp && !isLocalAcp && navigation.kind === "navigate" && navigation.step === 2) {
      void handleSave();
      return;
    }
    setWizardStep(navigation.step);
  };

  const navigateToStep = (requestedStep: number) => {
    applyWizardNavigation(
      isCommunityAcp
        ? isLocalAcp
          ? resolveWizardNavigation(wizardStep, requestedStep, LOCAL_ACP_WIZARD_STEPS.length, {
              instanceIdError,
              prerequisite: { step: 0, error: acpSelectionError },
            })
          : resolveAcpRegistryWizardNavigation(wizardStep, requestedStep, {
              instanceIdError,
              selectionError: acpSelectionError,
            })
        : resolveWizardNavigation(wizardStep, requestedStep, ADD_PROVIDER_WIZARD_STEPS.length, {
            instanceIdError,
          }),
    );
  };

  const handleAcpPrepared = (agent: AcpRegistrySearchAgent) => {
    setDriver(ACP_REGISTRY_DRIVER_KIND);
    setSelectedPresetId(null);
    const nextLabel = agent.name;
    const registryIconUrl = resolveOfficialAcpRegistryIconUrl(agent.icon);
    const nextInstanceId = deriveAvailableInstanceId(
      (candidateLabel) => deriveInstanceId(ACP_REGISTRY_DRIVER_KIND, candidateLabel),
      nextLabel,
      existingIds,
    );
    setSelectedAcp(agent);
    setIsManualAcpConfiguration(false);
    setIdentityByDriver((existing) =>
      updateProviderIdentityDraft(existing, ACP_REGISTRY_DRIVER_KIND, {
        label: nextLabel,
        instanceIdOverride: nextInstanceId,
      }),
    );
    setConfigByDriver((existing) => ({
      ...existing,
      [ACP_REGISTRY_DRIVER_KIND]: {
        agentId: agent.id,
        distribution: "auto",
        ...(registryIconUrl ? { registryIconUrl } : {}),
      },
    }));
    setHasAttemptedSubmit(false);
    setWizardStep(1);
  };

  const handleManualAcpConfiguration = () => {
    setDriver(ACP_REGISTRY_DRIVER_KIND);
    setSelectedPresetId(null);
    setSelectedAcp(null);
    setIsManualAcpConfiguration(true);
    setConfigByDriver((existing) => {
      const next = { ...existing };
      delete next[ACP_REGISTRY_DRIVER_KIND];
      return next;
    });
    setIdentityByDriver((existing) =>
      updateProviderIdentityDraft(existing, ACP_REGISTRY_DRIVER_KIND, {
        label: "",
        instanceIdOverride: null,
      }),
    );
    setHasAttemptedSubmit(false);
  };

  const handleLocalAcpConfiguration = () => {
    setDriver(ACP_REGISTRY_DRIVER_KIND);
    setSelectedPresetId(null);
    setSelectedAcp(null);
    setIsManualAcpConfiguration(true);
    setConfigByDriver((existing) => ({
      ...existing,
      [ACP_REGISTRY_DRIVER_KIND]: { source: "local", commandArgs: [] },
    }));
    setIdentityByDriver((existing) =>
      updateProviderIdentityDraft(existing, ACP_REGISTRY_DRIVER_KIND, {
        label: gt("Local ACP"),
        instanceIdOverride: null,
      }),
    );
    setLocalEnvironment([]);
    setHasAttemptedSubmit(false);
  };

  const handleSave = async () => {
    if (!readEnvironmentScope(environmentId, AuthProvidersManageScope)) return;
    if (isSaving || createdInstanceId) return;
    setHasAttemptedSubmit(true);
    if (instanceIdError !== null || (isCommunityAcp && acpSelectionError !== null)) return;

    const presetCommandPath =
      typeof configDraft.commandPath === "string" ? configDraft.commandPath.trim() : "";
    const config = selectedPreset
      ? {
          agentId: selectedPreset.agentId,
          distribution: "auto",
          ...(selectedPreset.iconUrl ? { registryIconUrl: selectedPreset.iconUrl } : {}),
          ...(presetCommandPath.length > 0 ? { commandPath: presetCommandPath } : {}),
        }
      : driver === "codex"
        ? { ...configDraft, setupMode: "existing" }
        : isPersonalAntigravity
          ? Object.fromEntries(
              Object.entries(configDraft).filter(([key]) => !GOOGLE_ACCOUNT_UNUSED_FIELDS.has(key)),
            )
          : configDraft;
    const hasConfig = Object.keys(config).length > 0;
    const normalizedAccentColor = normalizeProviderAccentColor(accentColor);
    const environment = selectedPreset
      ? presetEnvironment
      : isLocalAcp
        ? localEnvironment
        : EMPTY_ENVIRONMENT_DRAFT;

    const nextInstance: ProviderInstanceConfig = {
      driver,
      enabled: true,
      ...(label.trim().length > 0 ? { displayName: label.trim() } : {}),
      ...(normalizedAccentColor ? { accentColor: normalizedAccentColor } : {}),
      ...(hasConfig ? { config } : {}),
      ...(environment.length > 0 ? { environment } : {}),
    };
    const brandedId = ProviderInstanceId.make(instanceId);
    setIsSaving(true);
    const result = await persistProviderInstance({
      operation: "create",
      instanceId: brandedId,
      instance: nextInstance,
    });
    if (result._tag === "Failure") {
      const error = squashAtomCommandFailure(result);
      setIsSaving(false);
      toastManager.add({
        type: "error",
        title: gt("Could not add provider instance"),
        description:
          error instanceof Error
            ? (thrownErrorMessage(error, resolveMessage) ?? error.message)
            : gt("The settings update failed."),
      });
      return;
    }
    onCreated?.(brandedId, driver);
    if ((isCommunityAcp && !isLocalAcp) || isPersonalAntigravity) {
      setCreatedInstanceId(brandedId);
      setIsSaving(false);
      setWizardStep(2);
      return;
    }
    toastManager.add({
      type: "success",
      title: gt("Provider instance added"),
      description: gt("{provider} instance ''{instanceId}'' was added.", {
        provider: defaultLabel,
        instanceId,
      }),
    });
    onOpenChange(false);
  };

  if (addingChatGptAccount) {
    return (
      <AddManagedCodexAccountDialog
        environmentId={environmentId}
        onClose={() => onOpenChange(false)}
        onAccountCreated={(instanceId) => onCreated?.(instanceId, ProviderDriverKind.make("codex"))}
      />
    );
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <WizardPopup size="wide">
        <WizardHeader
          title={finishingAntigravity ? gt("Antigravity setup") : gt("Add provider")}
          description={
            finishingAntigravity ? undefined : (
              <T>
                Add an account or configure a provider on <Var>{environmentLabel}</Var>.
              </T>
            )
          }
        >
          {finishingAntigravity ? null : isCommunityAcp ? (
            <AddProviderInstanceWizardSteps
              currentStep={wizardStep}
              summaries={wizardStepSummaries}
              instanceIdError={instanceIdError}
              steps={isLocalAcp ? LOCAL_ACP_WIZARD_STEPS : ACP_REGISTRY_WIZARD_STEPS}
              disabled={isSaving || isPreparingRegistryAgent || createdInstanceId !== null}
              identityStep={1}
              prerequisite={{ step: 0, error: acpSelectionError }}
              onNavigation={applyWizardNavigation}
            />
          ) : (
            <AddProviderInstanceWizardSteps
              currentStep={wizardStep}
              summaries={wizardStepSummaries}
              instanceIdError={instanceIdError}
              disabled={isSaving || isPreparingRegistryAgent}
              onNavigation={applyWizardNavigation}
            />
          )}
        </WizardHeader>

        {finishingAntigravity ? (
          <AntigravityWizardSetupStep
            environmentId={environmentId}
            environmentLabel={environmentLabel}
            instanceId={createdInstanceId}
            binaryPath={
              typeof configDraft.binaryPath === "string" ? configDraft.binaryPath : undefined
            }
            readOnly={!canManageProviders}
            onFinish={() => onOpenChange(false)}
          />
        ) : createdInstanceId ? (
          <ProviderWizardAuthenticationStep
            environmentId={environmentId}
            environmentLabel={environmentLabel}
            instanceId={createdInstanceId}
            onFinish={() => onOpenChange(false)}
          />
        ) : (
          <>
            <WizardPanel
              className={cn(isCommunityAcp && wizardStep === identityStep && "min-h-72")}
            >
              <div className={cn("grid gap-3", wizardStep !== 0 && "hidden")}>
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div
                    id="add-instance-driver-label"
                    className="text-sm font-medium text-foreground"
                  >
                    {gt("Provider", { $context: "wizard step" })}
                  </div>
                  <div className="flex flex-wrap items-center gap-1" role="tablist">
                    {(
                      [
                        { id: "recommended", label: gt("Recommended") },
                        { id: "all", label: gt("All") },
                        { id: "domestic", label: gt("Domestic") },
                        { id: "global", label: gt("Global") },
                        ...(acpRegistryAllowed
                          ? [{ id: "community" as const, label: gt("ACP Registry") }]
                          : []),
                      ] as ReadonlyArray<{
                        readonly id: ProviderWizardCategoryTab;
                        readonly label: string;
                      }>
                    ).map((tab) => (
                      <Button
                        key={tab.id}
                        type="button"
                        role="tab"
                        aria-selected={categoryTab === tab.id}
                        variant={categoryTab === tab.id ? "secondary" : "ghost-muted"}
                        size="xs"
                        disabled={isPreparingRegistryAgent}
                        onClick={() => handleCategoryTabChange(tab.id)}
                      >
                        {tab.label}
                      </Button>
                    ))}
                  </div>
                </div>

                {categoryTab !== "community" ? (
                  <>
                    <InputGroup>
                      <InputGroupAddon align="inline-start">
                        <SearchIcon className="size-3.5 text-muted-foreground" aria-hidden />
                      </InputGroupAddon>
                      <InputGroupInput
                        size="sm"
                        aria-label={gt("Search providers")}
                        placeholder={gt("Search providers...")}
                        disabled={isPreparingRegistryAgent}
                        value={searchQuery}
                        onChange={(event) => {
                          const nextQuery = event.target.value;
                          setSearchQuery(nextQuery);
                          const matches = filterProviderCatalogOptions(
                            catalogOptions,
                            categoryTab,
                            nextQuery,
                          );
                          if (
                            matches.length > 0 &&
                            !matches.some((option) => option.key === selectedOptionKey)
                          ) {
                            selectCatalogOption(matches[0]!.key);
                          }
                        }}
                      />
                    </InputGroup>

                    {filteredCatalogOptions.length > 0 ? (
                      <ProviderOptionGrid
                        options={filteredCatalogOptions}
                        value={selectedOptionKey}
                        disabled={isPreparingRegistryAgent}
                        onValueChange={selectCatalogOption}
                        aria-labelledby="add-instance-driver-label"
                      />
                    ) : (
                      <p className="py-6 text-center text-sm text-muted-foreground">
                        {gt("No providers match your search.")}
                      </p>
                    )}

                    {!selectedPreset && driver === "claudeAgent" && (
                      <p className="text-xs text-muted-foreground">
                        {gt(
                          "Claude Code CLI runs tasks here. Claude Desktop is a separate app and cannot be selected as a provider.",
                        )}
                      </p>
                    )}
                    {!selectedPreset ? (
                      <MultipleAccountsNote environmentId={environmentId} driver={driver} />
                    ) : null}
                  </>
                ) : acpRegistryAllowed ? (
                  isCommunityAcp && isManualAcpConfiguration ? (
                    <div className="grid gap-4">
                      <div className="flex items-start justify-between gap-3">
                        <div>
                          <h3 className="text-sm font-medium text-foreground">
                            {isLocalAcp ? gt("Local ACP command") : gt("Enter manually")}
                          </h3>
                          <p className="mt-0.5 text-xs text-muted-foreground">
                            {isLocalAcp
                              ? gt("Run an installed ACP executable on {environment}.", {
                                  environment: environmentLabel,
                                })
                              : gt(
                                  "Enter an official registry ID and any local executable or auth override.",
                                )}
                          </p>
                        </div>
                        <Button
                          onClick={() => {
                            setIsManualAcpConfiguration(false);
                            setHasAttemptedSubmit(false);
                          }}
                          size="xs"
                          variant="ghost"
                        >
                          <T>Search registry</T>
                        </Button>
                      </div>
                      <SettingsGroup variant="plain">
                        <ProviderSettingsForm
                          definition={driverOption}
                          value={configDraft}
                          idPrefix="add-provider-acpRegistry-manual"
                          variant="settings"
                          onChange={setConfigDraft}
                          environmentId={environmentId}
                        />
                        {isLocalAcp ? (
                          <ProviderEnvironmentSection
                            environment={localEnvironment}
                            onChange={setLocalEnvironment}
                            secretSources={secretSources}
                            environmentId={environmentId}
                          />
                        ) : null}
                      </SettingsGroup>
                      {isCommunityAcp && hasAttemptedSubmit && acpSelectionError ? (
                        <p className="text-2xs text-destructive">{acpSelectionError}</p>
                      ) : null}
                    </div>
                  ) : (
                    <>
                      <AcpRegistrySearchStep
                        environmentId={environmentId}
                        registry={registry}
                        providerInstances={settings.providerInstances}
                        onPrepared={handleAcpPrepared}
                        onManualConfiguration={handleManualAcpConfiguration}
                        onLocalConfiguration={handleLocalAcpConfiguration}
                      />
                      {isCommunityAcp && hasAttemptedSubmit && acpSelectionError ? (
                        <p className="mt-2 text-2xs text-destructive">{acpSelectionError}</p>
                      ) : null}
                    </>
                  )
                ) : null}
              </div>

              {isCommunityAcp && wizardStep === 1 && selectedAcp ? (
                <div className="mb-4 flex items-start justify-between gap-3 border-b border-hairline pb-3">
                  <div className="min-w-0">
                    <p className="truncate text-sm font-medium text-foreground">
                      {selectedAcp.name}
                    </p>
                    <p className="mt-0.5 text-xs text-muted-foreground">
                      v{selectedAcp.version} · {selectedAcp.distribution}
                    </p>
                  </div>
                  <div className="flex shrink-0 gap-2 text-2xs">
                    {selectedAcp.website ? (
                      <a
                        aria-label={gt("Open documentation for {name} ({id})", {
                          name: selectedAcp.name,
                          id: selectedAcp.id,
                        })}
                        className="text-muted-foreground hover:text-foreground"
                        href={selectedAcp.website}
                        rel="noreferrer"
                        target="_blank"
                      >
                        <T>Docs</T>
                      </a>
                    ) : null}
                    {selectedAcp.repository ? (
                      <a
                        aria-label={gt("Open source for {name} ({id})", {
                          name: selectedAcp.name,
                          id: selectedAcp.id,
                        })}
                        className="text-muted-foreground hover:text-foreground"
                        href={selectedAcp.repository}
                        rel="noreferrer"
                        target="_blank"
                      >
                        {gt("Source", { $context: "link to source code" })}
                      </a>
                    ) : null}
                  </div>
                </div>
              ) : null}

              <SettingsGroup
                variant="plain"
                className={cn(wizardStep !== identityStep && "hidden")}
              >
                <SettingsRow
                  title={
                    <label htmlFor="add-provider-label">
                      {gt("Label", { $context: "noun, display name" })}
                    </label>
                  }
                  description={
                    <span id="add-provider-label-description">
                      <T>Shown in the provider list.</T>
                    </span>
                  }
                  control={
                    <Input
                      id="add-provider-label"
                      aria-describedby="add-provider-label-description"
                      size="sm"
                      className="w-full @min-[32rem]/settings-row:w-56"
                      placeholder={gt("e.g. Work")}
                      value={label}
                      onChange={(event) => setIdentityDraft({ label: event.target.value })}
                    />
                  }
                />
                <SettingsRow
                  title={
                    <label htmlFor="add-provider-instance-id">
                      <T>Instance ID</T>
                    </label>
                  }
                  description={
                    <span id="add-provider-instance-id-description">
                      <T>Letters, digits, '-', or '_'.</T>
                    </span>
                  }
                  status={
                    showInstanceIdError ? (
                      <span
                        id="add-provider-instance-id-error"
                        role="alert"
                        className="text-destructive"
                      >
                        {instanceIdError}
                      </span>
                    ) : undefined
                  }
                  control={
                    <Input
                      id="add-provider-instance-id"
                      aria-describedby={
                        showInstanceIdError
                          ? "add-provider-instance-id-description add-provider-instance-id-error"
                          : "add-provider-instance-id-description"
                      }
                      size="sm"
                      className="w-full @min-[32rem]/settings-row:w-56"
                      placeholder={`${selectedPreset?.defaultInstanceBaseId ?? driver}_work`}
                      value={instanceId}
                      onChange={(event) => {
                        setIdentityDraft({ instanceIdOverride: event.target.value });
                      }}
                      aria-invalid={showInstanceIdError}
                    />
                  }
                />
                <SettingsRow
                  title={gt("Accent color")}
                  description={gt("Optional marker shown in the picker.")}
                  control={
                    <ProviderAccentColorPicker
                      displayName={label || defaultLabel}
                      value={accentColor || undefined}
                      onCommit={(value) => setIdentityDraft({ accentColor: value })}
                      layout="inline"
                    />
                  }
                />
              </SettingsGroup>

              {selectedPreset ? (
                <SettingsGroup variant="plain" className={cn(wizardStep !== 2 && "hidden")}>
                  <SettingsRow
                    title={
                      <label htmlFor={`add-provider-preset-${selectedPreset.agentId}-command-path`}>
                        {gt("Executable path")}
                      </label>
                    }
                    description={gt(
                      "Optional local executable override. Leave blank to auto-install.",
                    )}
                    control={
                      <Input
                        id={`add-provider-preset-${selectedPreset.agentId}-command-path`}
                        size="sm"
                        className="w-full @min-[32rem]/settings-row:w-56"
                        placeholder={selectedPreset.localCommandPlaceholder}
                        value={
                          typeof configDraft.commandPath === "string" ? configDraft.commandPath : ""
                        }
                        onChange={(event) => {
                          const nextPath = event.target.value;
                          const nextConfig = { ...configDraft };
                          if (nextPath.length === 0) {
                            delete nextConfig.commandPath;
                          } else {
                            nextConfig.commandPath = nextPath;
                          }
                          setConfigDraft(nextConfig);
                        }}
                      />
                    }
                  />
                  {selectedPreset.environmentFields.map((field) => (
                    <ProviderEnvironmentFieldRow
                      key={field.name}
                      field={field}
                      variable={readProviderEnvironmentVariable(presetEnvironment, field.name)}
                      idPrefix={`add-provider-preset-${selectedPreset.agentId}`}
                      onCommit={(targetField, value) =>
                        setPresetEnvironment(
                          nextProviderEnvironmentWithFieldValue(
                            presetEnvironment,
                            targetField,
                            value,
                          ),
                        )
                      }
                      onSecretChange={(targetField, secret) =>
                        setPresetEnvironment(
                          nextProviderEnvironmentWithFieldSecret(
                            presetEnvironment,
                            targetField,
                            secret,
                          ),
                        )
                      }
                      onRemove={(targetField) =>
                        setPresetEnvironment(
                          providerEnvironmentWithoutNames(
                            presetEnvironment,
                            new Set([targetField.name]),
                          ),
                        )
                      }
                      secretSources={secretSources}
                      environmentId={environmentId}
                    />
                  ))}
                  <ProviderEnvironmentSection
                    environment={presetEnvironment}
                    onChange={setPresetEnvironment}
                    secretSources={secretSources}
                    environmentId={environmentId}
                  />
                </SettingsGroup>
              ) : !isCommunityAcp && driverSettingsFields.length > 0 ? (
                <SettingsGroup variant="plain" className={cn(wizardStep !== 2 && "hidden")}>
                  {isPersonalAntigravity ? (
                    <p className="px-3 py-2 text-sm text-muted-foreground sm:px-4">
                      {gt(
                        "Google sign-in needs no API key or GCP settings. Leave the executable path on Automatic unless you use a custom runtime.",
                      )}
                    </p>
                  ) : null}
                  <ProviderSettingsForm
                    definition={driverOption}
                    value={configDraft}
                    idPrefix={`add-provider-${driver}`}
                    variant="settings"
                    onChange={setConfigDraft}
                    managed={
                      driverLocks && { keys: driverLocks.configKeys, reason: driverLocks.reason }
                    }
                    hiddenFields={isPersonalAntigravity ? GOOGLE_ACCOUNT_UNUSED_FIELDS : undefined}
                    environmentId={environmentId}
                  />
                </SettingsGroup>
              ) : !isCommunityAcp && wizardStep === 2 ? (
                <div className="grid gap-2">
                  <p className="text-sm text-muted-foreground">
                    <T>This driver has no required configuration. You can add the instance now.</T>
                  </p>
                </div>
              ) : null}
            </WizardPanel>

            <WizardFooter>
              <Button
                variant={wizardStep === 0 ? "ghost-muted" : "outline"}
                size="sm"
                disabled={isSaving || isPreparingRegistryAgent}
                onClick={() => {
                  if (wizardStep === 0) {
                    onOpenChange(false);
                    return;
                  }
                  setWizardStep((step) => Math.max(0, step - 1));
                }}
              >
                {wizardStep === 0 ? gt("Cancel") : gt("Back")}
              </Button>
              {wizardStep === 0 && !selectedPreset && driver === "codex" ? (
                <>
                  <Button variant="outline" size="sm" onClick={() => navigateToStep(1)}>
                    <T>Configure manually</T>
                  </Button>
                  {driverLocks?.configKeys.has("setupMode") ? null : (
                    <ChatGptConnectionButton
                      size="sm"
                      onClick={() => setAddingChatGptAccount(true)}
                    />
                  )}
                </>
              ) : wizardStep < (isCommunityAcp ? 1 : 2) ? (
                <Button
                  size="sm"
                  disabled={isPreparingRegistryAgent}
                  onClick={() => navigateToStep(wizardStep + 1)}
                >
                  <T>Next</T>
                </Button>
              ) : (
                <Button
                  size="sm"
                  disabled={isSaving || !canManageProviders}
                  onClick={() => void handleSave()}
                >
                  {isSaving
                    ? gt("Adding...")
                    : isPersonalAntigravity
                      ? gt("Continue setup")
                      : isCommunityAcp && !isLocalAcp
                        ? gt("Continue to sign-in")
                        : gt("Add instance")}
                </Button>
              )}
            </WizardFooter>
          </>
        )}
      </WizardPopup>
    </Dialog>
  );
}
