import {
  ProviderInstanceId,
  type EnvironmentId,
  type ModelSelection,
  type ServerProvider,
  type UnifiedSettings,
} from "@coop-code/contracts";
import { createModelSelection, pickModelSelection } from "@coop-code/shared/model";
import { ArrowDownIcon, ArrowUpIcon, PlusIcon, Trash2Icon } from "lucide-react";
import { useState } from "react";
import { T, useGT } from "gt-react";

import { getCustomModelOptionsByInstance } from "../../modelSelection";
import { resolveAntigravitySelection } from "../../acpModelSelection";
import type { ProviderInstanceEntry } from "../../providerInstances";
import { ProviderModelPicker } from "../chat/ProviderModelPicker";
import { TraitsPicker } from "../chat/TraitsPicker";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { SETTINGS_PICKER_TRIGGER_CLASSNAME } from "./settingsLayout";
import {
  appendModelSelectionUnique,
  isModelSelectionInstanceDisabled,
  moveChainItem,
  removeChainItem,
} from "./PresetsSettingsPanel.logic";

interface ModelChainEditorProps {
  readonly environmentId: EnvironmentId;
  readonly chain: ReadonlyArray<ModelSelection>;
  readonly instanceEntries: ReadonlyArray<ProviderInstanceEntry>;
  readonly enabledInstanceIds: ReadonlySet<string>;
  readonly settings: UnifiedSettings;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly defaultCandidate: ModelSelection | null;
  readonly disabled?: boolean;
  readonly emptyText: string;
  readonly onChange: (next: ModelSelection[]) => void;
}

function ChainItemRow({
  environmentId,
  index,
  total,
  item,
  instanceEntries,
  enabledInstanceIds,
  settings,
  providers,
  disabled,
  onReplace,
  onMove,
  onRemove,
}: {
  readonly environmentId: EnvironmentId;
  readonly index: number;
  readonly total: number;
  readonly item: ModelSelection;
  readonly instanceEntries: ReadonlyArray<ProviderInstanceEntry>;
  readonly enabledInstanceIds: ReadonlySet<string>;
  readonly settings: UnifiedSettings;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly disabled: boolean;
  readonly onReplace: (next: ModelSelection) => void;
  readonly onMove: (direction: -1 | 1) => void;
  readonly onRemove: () => void;
}) {
  const gt = useGT();
  const instanceDisabled = isModelSelectionInstanceDisabled(item, enabledInstanceIds);
  const entry = instanceEntries.find((candidate) => candidate.instanceId === item.instanceId);
  const modelOptions = getCustomModelOptionsByInstance(
    settings,
    providers,
    item.instanceId,
    item.model,
  );
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border bg-background/60 px-3 py-2">
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <Badge variant="outline">#{index + 1}</Badge>
        <ProviderModelPicker
          environmentId={environmentId}
          disabled={disabled}
          activeInstanceId={item.instanceId}
          model={item.model}
          lockedProvider={null}
          instanceEntries={instanceEntries}
          modelOptionsByInstance={modelOptions}
          isComposerOwned={false}
          triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
          onInstanceModelChange={(instanceId, model) =>
            onReplace(pickModelSelection(item, instanceId, model))
          }
        />
        {entry && !instanceDisabled ? (
          <TraitsPicker
            provider={entry.driverKind}
            models={entry.models}
            model={item.model}
            modelOptions={item.options ?? []}
            allowPromptInjectedEffort={false}
            triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
            onModelOptionsChange={(options) =>
              onReplace(createModelSelection(item.instanceId, item.model, options))
            }
          />
        ) : null}
        {instanceDisabled ? (
          <Badge variant="warning">{gt("Instance disabled: reselect")}</Badge>
        ) : null}
      </div>
      <div className="flex items-center gap-1">
        <Button
          type="button"
          size="icon-xs"
          variant="ghost"
          disabled={disabled || index === 0}
          aria-label={gt("Move fallback up")}
          onClick={() => onMove(-1)}
        >
          <ArrowUpIcon className="size-3.5" />
        </Button>
        <Button
          type="button"
          size="icon-xs"
          variant="ghost"
          disabled={disabled || index === total - 1}
          aria-label={gt("Move fallback down")}
          onClick={() => onMove(1)}
        >
          <ArrowDownIcon className="size-3.5" />
        </Button>
        <Button
          type="button"
          size="icon-xs"
          variant="ghost"
          disabled={disabled}
          aria-label={gt("Remove fallback model")}
          onClick={onRemove}
        >
          <Trash2Icon className="size-3.5" />
        </Button>
      </div>
    </div>
  );
}

export function ModelChainEditor({
  environmentId,
  chain,
  instanceEntries,
  enabledInstanceIds,
  settings,
  providers,
  defaultCandidate,
  disabled = false,
  emptyText,
  onChange,
}: ModelChainEditorProps) {
  const [pendingCandidate, setPendingCandidate] = useState<ModelSelection | null>(defaultCandidate);
  const requested = pendingCandidate ?? defaultCandidate;
  const candidate = requested && resolveAntigravitySelection(requested, providers);
  const picks = chain.map((item) => resolveAntigravitySelection(item, providers));
  const candidateInstanceId =
    candidate?.instanceId ?? instanceEntries[0]?.instanceId ?? ("" as ProviderInstanceId);
  const candidateModel = candidate?.model ?? "";
  const candidateOptions = getCustomModelOptionsByInstance(
    settings,
    providers,
    candidateInstanceId,
    candidateModel,
  );

  return (
    <div className="space-y-2.5">
      {chain.length === 0 ? (
        <p className="text-xs text-muted-foreground">{emptyText}</p>
      ) : (
        <div className="space-y-2">
          {chain.map((item, index) => (
            <ChainItemRow
              key={`${item.instanceId}:${item.model}`}
              environmentId={environmentId}
              index={index}
              total={chain.length}
              item={picks[index]!}
              instanceEntries={instanceEntries}
              enabledInstanceIds={enabledInstanceIds}
              settings={settings}
              providers={providers}
              disabled={disabled}
              onReplace={(next) => {
                if (
                  picks.some(
                    (existing, idx) =>
                      idx !== index &&
                      existing.instanceId === next.instanceId &&
                      existing.model === next.model,
                  )
                ) {
                  return;
                }
                const copy = [...chain];
                copy[index] = next;
                onChange(copy);
              }}
              onMove={(direction) => onChange(moveChainItem(chain, index, direction))}
              onRemove={() => onChange(removeChainItem(chain, index))}
            />
          ))}
        </div>
      )}

      {instanceEntries.length > 0 && candidate ? (
        <div className="flex flex-wrap items-center gap-2 pt-1">
          <ProviderModelPicker
            environmentId={environmentId}
            disabled={disabled}
            activeInstanceId={candidateInstanceId}
            model={candidateModel}
            lockedProvider={null}
            instanceEntries={instanceEntries}
            modelOptionsByInstance={candidateOptions}
            isComposerOwned={false}
            triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
            onInstanceModelChange={(instanceId, model) =>
              setPendingCandidate(pickModelSelection(candidate, instanceId, model))
            }
          />
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={
              disabled ||
              !candidate.instanceId.trim() ||
              !candidate.model.trim() ||
              picks.some(
                (entry) =>
                  entry.instanceId === candidate.instanceId && entry.model === candidate.model,
              )
            }
            onClick={() => onChange(appendModelSelectionUnique(chain, candidate))}
          >
            <PlusIcon className="size-3.5" />
            <T>Add fallback</T>
          </Button>
        </div>
      ) : null}
    </div>
  );
}
