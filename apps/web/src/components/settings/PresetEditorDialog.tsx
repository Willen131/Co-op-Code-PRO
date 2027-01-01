import {
  DEFAULT_AGENT_PRESET_MAX_TOOL_CALLS,
  MIN_AGENT_PRESET_CONTEXT_TOKENS,
  ProviderInstanceId,
  type AgentPreset,
  type EnvironmentId,
  type McpExtensionToolGroup,
  type ModelSelection,
  type ServerProvider,
  type UnifiedSettings,
} from "@coop-code/contracts";
import { createModelSelection, pickModelSelection } from "@coop-code/shared/model";
import { useState } from "react";
import { T, useGT, useMessages } from "gt-react";

import { PROVIDER_SETUP_MESSAGES } from "../../i18n/providerSetupMessages";
import { getCustomModelOptionsByInstance } from "../../modelSelection";
import { resolveAntigravitySelection } from "../../acpModelSelection";
import type { ProviderInstanceEntry } from "../../providerInstances";
import { isModelCapabilitiesUnprobed } from "../../providerModels";
import { ProviderModelPicker } from "../chat/ProviderModelPicker";
import { getTraitsSectionVisibility, TraitsPicker } from "../chat/TraitsPicker";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import {
  Dialog,
  DialogClose,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Input } from "../ui/input";
import { Label } from "../ui/label";
import { Switch } from "../ui/switch";
import { Textarea } from "../ui/textarea";
import { toastManager } from "../ui/toast";
import { ModelChainEditor } from "./ModelChainEditor";
import {
  CONTEXT_TOKEN_TIERS,
  isModelSelectionInstanceDisabled,
  slugifyPresetId,
  togglePresetPreloadToolGroup,
  validatePresetDraft,
  type PresetDraft,
  type PresetValidationFailureReason,
} from "./PresetsSettingsPanel.logic";
import { SETTINGS_PICKER_TRIGGER_CLASSNAME } from "./settingsLayout";

function presetErrorDescription(
  reason: PresetValidationFailureReason,
  gt: ReturnType<typeof useGT>,
): string {
  switch (reason) {
    case "missing_name":
      return gt("Enter a display name for this preset.");
    case "missing_id":
      return gt("Enter a unique identifier for this preset.");
    case "duplicate_id":
      return gt("Another preset already uses this ID. Choose a unique ID.");
    case "missing_model":
      return gt("Choose a provider instance and model.");
    case "invalid_max_tokens":
      return gt("Custom context token cap must be an integer of at least 32,000.");
    case "invalid_max_turns":
      return gt("Fallback max turns must be a positive integer.");
    case "invalid_max_tool_calls":
      return gt("Max tool calls must be a positive integer, or leave blank to use the default.");
  }
}

export function PresetEditorDialog({
  environmentId,
  initialDraft,
  existingPresets,
  instanceEntries,
  enabledInstanceIds,
  settings,
  providers,
  defaultCandidate,
  onSave,
  onClose,
}: {
  readonly environmentId: EnvironmentId;
  readonly initialDraft: PresetDraft;
  readonly existingPresets: ReadonlyArray<AgentPreset>;
  readonly instanceEntries: ReadonlyArray<ProviderInstanceEntry>;
  readonly enabledInstanceIds: ReadonlySet<string>;
  readonly settings: UnifiedSettings;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly defaultCandidate: ModelSelection | null;
  readonly onSave: (preset: AgentPreset, originalId: string | null) => void;
  readonly onClose: () => void;
}) {
  const gt = useGT();
  const resolve = useMessages();
  const [draft, setDraft] = useState<PresetDraft>(initialDraft);
  const otherIds = new Set(
    existingPresets
      .filter((preset) => preset.id !== draft.editingOriginalId)
      .map((preset) => preset.id),
  );
  const validation = validatePresetDraft(draft, existingPresets);
  const stored = draft.modelSelection ?? defaultCandidate;
  const selection = stored && resolveAntigravitySelection(stored, providers);
  const activeInstanceId =
    selection?.instanceId ?? instanceEntries[0]?.instanceId ?? ("" as ProviderInstanceId);
  const activeModel = selection?.model ?? "";
  const instanceDisabled = isModelSelectionInstanceDisabled(
    draft.modelSelection,
    enabledInstanceIds,
  );
  const activeEntry = instanceEntries.find(
    (candidate) => candidate.instanceId === activeInstanceId,
  );
  const traitsVisibility =
    activeEntry && selection && !instanceDisabled
      ? getTraitsSectionVisibility({
          provider: activeEntry.driverKind,
          models: activeEntry.models,
          model: selection.model,
          modelOptions: selection.options ?? [],
          allowPromptInjectedEffort: false,
          resolve,
        })
      : null;
  const showUnprobedOptionsHint =
    activeEntry !== undefined &&
    selection !== null &&
    !instanceDisabled &&
    !traitsVisibility?.hasAnyControls &&
    isModelCapabilitiesUnprobed(activeEntry.models, selection.model, activeEntry.driverKind);
  const modelOptions = getCustomModelOptionsByInstance(
    settings,
    providers,
    activeInstanceId,
    activeModel,
  );

  const handleSave = () => {
    if (!validation.ok) {
      toastManager.add({
        type: "error",
        title: gt("Preset cannot be saved"),
        description: presetErrorDescription(validation.reason, gt),
      });
      return;
    }
    onSave(validation.preset, draft.editingOriginalId);
  };

  const sliderValue = Math.min(
    256_000,
    Math.max(MIN_AGENT_PRESET_CONTEXT_TOKENS, Number(draft.maxContextTokensInput) || 64_000),
  );
  const preloadToolGroupOptions: ReadonlyArray<{
    readonly value: McpExtensionToolGroup;
    readonly label: string;
  }> = [
    { value: "browser", label: gt("Browser") },
    { value: "preview", label: gt("Preview") },
    { value: "devices", label: gt("Devices") },
  ];

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogPopup>
        <DialogHeader>
          <DialogTitle>
            {draft.editingOriginalId ? gt("Edit preset") : gt("New preset")}
          </DialogTitle>
          <DialogDescription>
            <T>
              Combine a target model, read-only workspace lock, context budget cap, and optional
              role instructions into a reusable preset.
            </T>
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          <div className="min-w-0 space-y-5">
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="space-y-1.5">
                <Label htmlFor="preset-name">
                  <T>Display name</T>
                </Label>
                <Input
                  id="preset-name"
                  placeholder={gt("e.g. Fast Read-Only Reviewer")}
                  value={draft.name}
                  onChange={(event) => {
                    const name = event.target.value;
                    setDraft((current) => ({
                      ...current,
                      name,
                      id: current.idManuallyEdited ? current.id : slugifyPresetId(name, otherIds),
                    }));
                  }}
                />
              </div>
              <div className="space-y-1.5">
                <Label htmlFor="preset-id">
                  <T>Preset ID</T>
                </Label>
                <Input
                  id="preset-id"
                  placeholder="fast-reviewer"
                  value={draft.id}
                  onChange={(event) =>
                    setDraft((current) => ({
                      ...current,
                      id: event.target.value,
                      idManuallyEdited: true,
                    }))
                  }
                />
                {!validation.ok && validation.reason === "duplicate_id" ? (
                  <p className="text-xs text-destructive">
                    <T>This ID is already in use by another preset.</T>
                  </p>
                ) : null}
              </div>
            </div>

            <div className="space-y-2">
              <Label>
                <T>Model & reasoning effort</T>
              </Label>
              {instanceDisabled && draft.modelSelection ? (
                <div className="flex flex-wrap items-center gap-2 rounded-xl border border-warning/30 bg-warning-surface px-3.5 py-2.5 text-xs text-text-primary">
                  <Badge variant="warning">{gt("Instance disabled")}</Badge>
                  <span>
                    {gt(
                      'Provider instance "{instanceId}" is currently disabled. Choose an active model below to update it.',
                      { instanceId: draft.modelSelection.instanceId },
                    )}
                  </span>
                </div>
              ) : null}
              <div className="flex flex-wrap items-center gap-2">
                <ProviderModelPicker
                  environmentId={environmentId}
                  activeInstanceId={activeInstanceId}
                  model={activeModel}
                  lockedProvider={null}
                  instanceEntries={instanceEntries}
                  modelOptionsByInstance={modelOptions}
                  isComposerOwned={false}
                  triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
                  onInstanceModelChange={(instanceId, model) =>
                    setDraft((current) => ({
                      ...current,
                      modelSelection: pickModelSelection(selection, instanceId, model),
                    }))
                  }
                />
                {activeEntry && selection && !instanceDisabled ? (
                  <TraitsPicker
                    provider={activeEntry.driverKind}
                    models={activeEntry.models}
                    model={selection.model}
                    modelOptions={selection.options ?? []}
                    allowPromptInjectedEffort={false}
                    triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
                    onModelOptionsChange={(options) =>
                      setDraft((current) => ({
                        ...current,
                        modelSelection: createModelSelection(
                          selection.instanceId,
                          selection.model,
                          options,
                        ),
                      }))
                    }
                  />
                ) : null}
                {showUnprobedOptionsHint ? (
                  <span className="text-xs text-muted-foreground">
                    {resolve(PROVIDER_SETUP_MESSAGES.optionsLoadOnSwitch)}
                  </span>
                ) : null}
              </div>
            </div>

            <div className="flex items-center justify-between gap-4 rounded-xl bg-subcard px-4 py-3.5">
              <div className="min-w-0 space-y-0.5">
                <Label htmlFor="preset-read-only">
                  <T>Read-only lock</T>
                </Label>
                <p className="text-xs text-text-muted">
                  <T>
                    Prevents file writes and skips creating extra worktree branches. Required for
                    silent checks and local Git commit triggers.
                  </T>
                </p>
              </div>
              <Switch
                id="preset-read-only"
                checked={draft.readOnly}
                onCheckedChange={(readOnly) =>
                  setDraft((current) => ({
                    ...current,
                    readOnly,
                    ...(readOnly ? { preloadToolGroups: [] } : {}),
                  }))
                }
              />
            </div>

            <div className="min-w-0 space-y-2.5 rounded-xl bg-subcard px-4 py-3.5">
              <div className="min-w-0 space-y-0.5">
                <Label>
                  <T>Preload extension tools on first turn</T>
                </Label>
                <p className="text-xs text-text-muted">
                  {draft.readOnly ? (
                    <T>
                      Disabled while read-only lock is enabled. Read-only presets do not mount write
                      extension tools.
                    </T>
                  ) : (
                    <T>
                      Preload selected built-in extension tool groups on the first turn instead of
                      loading them on demand.
                    </T>
                  )}
                </p>
              </div>
              <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                {preloadToolGroupOptions.map((option) => {
                  const selected =
                    !draft.readOnly && draft.preloadToolGroups.includes(option.value);
                  return (
                    <Button
                      key={option.value}
                      type="button"
                      size="sm-pill"
                      variant={selected ? "default" : "outline"}
                      disabled={draft.readOnly}
                      aria-pressed={selected}
                      onClick={() =>
                        setDraft((current) => ({
                          ...current,
                          preloadToolGroups: togglePresetPreloadToolGroup(
                            current.preloadToolGroups,
                            option.value,
                          ),
                        }))
                      }
                    >
                      {option.label}
                    </Button>
                  );
                })}
              </div>
            </div>

            <div className="space-y-3 rounded-xl bg-subcard px-4 py-3.5">
              <div className="flex items-center justify-between gap-4">
                <div className="min-w-0 space-y-0.5">
                  <Label htmlFor="preset-limit-tokens">
                    <T>Custom context token cap</T>
                  </Label>
                  <p className="text-xs text-text-muted">
                    {draft.limitContextTokens ? (
                      <T>Trigger handoff summary once cumulative context reaches this budget.</T>
                    ) : (
                      <T>Off: follows the selected model window automatically (null).</T>
                    )}
                  </p>
                </div>
                <Switch
                  id="preset-limit-tokens"
                  checked={draft.limitContextTokens}
                  onCheckedChange={(limitContextTokens) =>
                    setDraft((current) => ({ ...current, limitContextTokens }))
                  }
                />
              </div>

              {draft.limitContextTokens ? (
                <div className="space-y-3 pt-1">
                  <input
                    type="range"
                    min={MIN_AGENT_PRESET_CONTEXT_TOKENS}
                    max={256_000}
                    step={8_000}
                    aria-label={gt("Context token cap slider")}
                    value={sliderValue}
                    onChange={(event) =>
                      setDraft((current) => ({
                        ...current,
                        maxContextTokensInput: event.target.value,
                      }))
                    }
                    className="w-full accent-primary"
                  />
                  <div className="flex flex-wrap items-center gap-1.5">
                    {CONTEXT_TOKEN_TIERS.map((tier) => (
                      <Button
                        key={tier}
                        type="button"
                        size="sm-pill"
                        variant={
                          Number(draft.maxContextTokensInput) === tier ? "default" : "outline"
                        }
                        onClick={() =>
                          setDraft((current) => ({
                            ...current,
                            maxContextTokensInput: String(tier),
                          }))
                        }
                      >
                        {tier / 1000}k
                      </Button>
                    ))}
                  </div>
                  <div className="grid gap-3 sm:grid-cols-2">
                    <div className="space-y-1">
                      <Label htmlFor="preset-max-tokens">
                        <T>Max context tokens (min 32,000)</T>
                      </Label>
                      <Input
                        id="preset-max-tokens"
                        type="number"
                        nativeInput
                        min={MIN_AGENT_PRESET_CONTEXT_TOKENS}
                        step={1000}
                        value={draft.maxContextTokensInput}
                        onChange={(event) =>
                          setDraft((current) => ({
                            ...current,
                            maxContextTokensInput: event.target.value,
                          }))
                        }
                      />
                    </div>
                    <div className="space-y-1">
                      <Label htmlFor="preset-max-turns">
                        <T>Fallback max turns</T>
                      </Label>
                      <Input
                        id="preset-max-turns"
                        type="number"
                        nativeInput
                        min={1}
                        value={draft.maxTurnsFallbackInput}
                        onChange={(event) =>
                          setDraft((current) => ({
                            ...current,
                            maxTurnsFallbackInput: event.target.value,
                          }))
                        }
                      />
                    </div>
                  </div>
                  {!validation.ok && validation.reason === "invalid_max_tokens" ? (
                    <p className="text-xs text-destructive">
                      <T>Context token cap must be at least 32,000.</T>
                    </p>
                  ) : null}
                </div>
              ) : null}
            </div>

            <div className="min-w-0 space-y-2.5 rounded-xl bg-subcard px-4 py-3.5">
              <div className="min-w-0 space-y-0.5">
                <Label htmlFor="preset-max-tool-calls">
                  <T>Max tool calls</T>
                </Label>
                <p className="text-xs text-text-muted">
                  {gt(
                    "This per-turn budget is independent of the context limit. Calls in progress may exceed it during wrap-up. Leave blank to restore the default ({defaultLimit}).",
                    { defaultLimit: DEFAULT_AGENT_PRESET_MAX_TOOL_CALLS },
                  )}
                </p>
              </div>
              <Input
                id="preset-max-tool-calls"
                type="text"
                inputMode="numeric"
                spellCheck={false}
                placeholder={gt("Default ({defaultLimit})", {
                  defaultLimit: DEFAULT_AGENT_PRESET_MAX_TOOL_CALLS,
                })}
                value={draft.maxToolCallsInput}
                aria-invalid={!validation.ok && validation.reason === "invalid_max_tool_calls"}
                onChange={(event) =>
                  setDraft((current) => ({
                    ...current,
                    maxToolCallsInput: event.target.value,
                  }))
                }
              />
              {!validation.ok && validation.reason === "invalid_max_tool_calls" ? (
                <p className="text-xs text-destructive">
                  {presetErrorDescription("invalid_max_tool_calls", gt)}
                </p>
              ) : null}
            </div>

            <div className="space-y-1.5">
              <Label htmlFor="preset-instructions">
                <T>Role instructions (optional)</T>
              </Label>
              <Textarea
                id="preset-instructions"
                placeholder={gt(
                  'Leave blank ("") to use this preset purely as a quick model + read-only + context budget switch, or enter system prompt instructions...',
                )}
                value={draft.instructions}
                onChange={(event) =>
                  setDraft((current) => ({ ...current, instructions: event.target.value }))
                }
              />
              <p className="text-xs text-muted-foreground">
                <T>
                  Leaving instructions empty is valid and turns the preset into a pure model,
                  read-only lock, and token budget toggle without injecting extra prompt text.
                </T>
              </p>
            </div>

            <div className="space-y-1.5">
              <Label>
                <T>Preset fallback chain (optional)</T>
              </Label>
              <ModelChainEditor
                environmentId={environmentId}
                chain={draft.fallbackChain}
                instanceEntries={instanceEntries}
                enabledInstanceIds={enabledInstanceIds}
                settings={settings}
                providers={providers}
                defaultCandidate={defaultCandidate}
                emptyText={gt("Inherits the global quota fallback chain unless overridden here.")}
                onChange={(fallbackChain) => setDraft((current) => ({ ...current, fallbackChain }))}
              />
            </div>
          </div>
        </DialogPanel>
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="outline" size="sm-pill" />}>
            <T>Cancel</T>
          </DialogClose>
          <Button type="button" size="sm-pill" disabled={!validation.ok} onClick={handleSave}>
            {draft.editingOriginalId ? gt("Save preset") : gt("Create preset")}
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}
