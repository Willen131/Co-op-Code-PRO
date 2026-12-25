import { AuthSettingsWriteScope, type AgentPreset, type EnvironmentId } from "@coop-code/contracts";
import { useAtomValue } from "@effect/atom-react";
import { LockIcon, PencilIcon, PlusIcon, Trash2Icon } from "lucide-react";
import { lazy, Suspense, useState } from "react";
import { T, useGT } from "gt-react";

import { requestConfirmDialog } from "../../confirmDialog";
import { useEnvironmentSettings, useUpdateEnvironmentSettings } from "../../hooks/useSettings";
import {
  providerInstanceEntriesFor,
  resolveProjectDefaultProviderModelSelection,
} from "../../providerInstances";
import { EMPTY_SERVER_PROVIDERS, serverEnvironment } from "../../state/server";
import { useEnvironmentScope } from "../../state/session";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import {
  createEmptyPresetDraft,
  isModelSelectionInstanceDisabled,
  presetToDraft,
  type PresetDraft,
} from "./PresetsSettingsPanel.logic";
import { QuotaFallbackChainSection } from "./QuotaFallbackChainSection";
import { useSettingsScope } from "./SettingsScopeContext";
import { SettingsPageContainer, SettingsRow, SettingsSection } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

const PresetEditorDialog = lazy(() =>
  import("./PresetEditorDialog").then((module) => ({ default: module.PresetEditorDialog })),
);

export function PresetsSettingsPanel() {
  const setting = useSearchableSetting();
  const { environment } = useSettingsScope();
  const connected =
    environment?.connection.phase === "connected" && environment.serverConfig !== null;

  return (
    <SettingsPageContainer>
      {connected ? (
        <EnvironmentPresetsContent
          key={environment.environmentId}
          environmentId={environment.environmentId}
        />
      ) : (
        <SettingsSection {...setting("agent-presets")} variant="subcard">
          <p className="px-4 py-3.5 text-sm text-text-muted">
            <T>Connect an environment to manage agent presets and quota fallback chains.</T>
          </p>
        </SettingsSection>
      )}
    </SettingsPageContainer>
  );
}

function EnvironmentPresetsContent({ environmentId }: { readonly environmentId: EnvironmentId }) {
  const setting = useSearchableSetting();
  const gt = useGT();
  const settings = useEnvironmentSettings(environmentId);
  const updateSettings = useUpdateEnvironmentSettings(environmentId);
  const providers =
    useAtomValue(serverEnvironment.providersValueAtom(environmentId)) ?? EMPTY_SERVER_PROVIDERS;
  const canWrite = useEnvironmentScope(environmentId, AuthSettingsWriteScope);
  const instanceEntries = providerInstanceEntriesFor(providers, settings, null);
  const enabledInstanceIds = new Set(
    instanceEntries.filter((entry) => entry.enabled).map((entry) => entry.instanceId),
  );
  const defaultCandidate =
    settings.defaultModelSelection ??
    resolveProjectDefaultProviderModelSelection(providers, settings, null);
  const [editingDraft, setEditingDraft] = useState<PresetDraft | null>(null);
  const presets = settings.agentPresets;

  const handleSavePreset = (nextPreset: AgentPreset, originalId: string | null) => {
    const nextPresets =
      originalId === null
        ? [...presets, nextPreset]
        : presets.map((item) => (item.id === originalId ? nextPreset : item));
    updateSettings({ agentPresets: nextPresets });
    setEditingDraft(null);
  };

  const handleDeletePreset = async (preset: AgentPreset) => {
    const message = `${gt('Delete preset "{name}"?', { name: preset.name })}\n${gt("Scheduled tasks or threads referencing its ID will fall back to default settings.")}`;
    const confirmed =
      (await requestConfirmDialog(message, { variant: "destructive" })) ?? window.confirm(message);
    if (!confirmed) return;
    updateSettings({
      agentPresets: presets.filter((candidate) => candidate.id !== preset.id),
    });
  };

  return (
    <>
      <SettingsSection
        {...setting("agent-presets")}
        headerAction={
          <Button
            type="button"
            size="sm-pill"
            variant="outline"
            disabled={!canWrite}
            onClick={() => setEditingDraft(createEmptyPresetDraft(defaultCandidate, presets))}
          >
            <PlusIcon className="size-3.5" />
            <T>New preset</T>
          </Button>
        }
      >
        {presets.length === 0 ? (
          <SettingsRow
            title={gt("No agent presets yet")}
            description={gt(
              "Create four-element presets (model, read-only lock, context token cap, and optional instructions) for quick switching and silent scheduled checks.",
            )}
          />
        ) : (
          presets.map((preset) => {
            const instanceDisabled = isModelSelectionInstanceDisabled(
              preset.modelSelection,
              enabledInstanceIds,
            );
            return (
              <SettingsRow
                key={preset.id}
                title={preset.name}
                description={
                  preset.instructions.trim()
                    ? preset.instructions
                    : gt("Quick switch preset (no custom prompt instructions)")
                }
                status={
                  <div className="flex flex-wrap items-center gap-1.5">
                    <Badge variant="outline">{preset.id}</Badge>
                    <Badge variant="secondary">
                      {preset.modelSelection.instanceId}:{preset.modelSelection.model}
                    </Badge>
                    {preset.readOnly ? (
                      <Badge variant="info">
                        <LockIcon />
                        <T>Read-only</T>
                      </Badge>
                    ) : null}
                    <Badge variant="outline">
                      {preset.maxContextTokens === null
                        ? gt("Follows model window")
                        : gt("{k}k token cap", {
                            k: Math.round(preset.maxContextTokens / 1000),
                          })}
                    </Badge>
                    {instanceDisabled ? (
                      <Badge variant="warning">
                        {gt("Instance disabled: edit to reselect model")}
                      </Badge>
                    ) : null}
                  </div>
                }
                control={
                  <div className="flex items-center gap-1.5">
                    <Button
                      type="button"
                      size="sm-pill"
                      variant="outline"
                      disabled={!canWrite}
                      onClick={() => setEditingDraft(presetToDraft(preset))}
                    >
                      <PencilIcon className="size-3.5" />
                      <T>Edit</T>
                    </Button>
                    <Button
                      type="button"
                      size="icon-sm-pill"
                      variant="ghost"
                      disabled={!canWrite}
                      aria-label={gt("Delete {name}", { name: preset.name })}
                      onClick={() => void handleDeletePreset(preset)}
                    >
                      <Trash2Icon className="size-3.5" />
                    </Button>
                  </div>
                }
              />
            );
          })
        )}
      </SettingsSection>

      <QuotaFallbackChainSection
        environmentId={environmentId}
        settings={settings}
        providers={providers}
        instanceEntries={instanceEntries}
        enabledInstanceIds={enabledInstanceIds}
        defaultCandidate={defaultCandidate}
        canWrite={canWrite}
        onUpdate={updateSettings}
      />

      {editingDraft ? (
        <Suspense fallback={null}>
          <PresetEditorDialog
            environmentId={environmentId}
            initialDraft={editingDraft}
            existingPresets={presets}
            instanceEntries={instanceEntries}
            enabledInstanceIds={enabledInstanceIds}
            settings={settings}
            providers={providers}
            defaultCandidate={defaultCandidate}
            onSave={handleSavePreset}
            onClose={() => setEditingDraft(null)}
          />
        </Suspense>
      ) : null}
    </>
  );
}
