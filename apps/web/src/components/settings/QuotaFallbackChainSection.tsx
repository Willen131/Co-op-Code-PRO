import {
  DEFAULT_QUOTA_COOLDOWN_MINUTES,
  type EnvironmentId,
  type ModelSelection,
  type ServerProvider,
  type ServerSettingsPatch,
  type UnifiedSettings,
} from "@coop-code/contracts";
import { useState } from "react";
import { T, useGT } from "gt-react";

import type { ProviderInstanceEntry } from "../../providerInstances";
import { Button } from "../ui/button";
import { isImeComposingKeyEvent } from "../ui/ime-enter-guard";
import { Input } from "../ui/input";
import { toastManager } from "../ui/toast";
import { ModelChainEditor } from "./ModelChainEditor";
import { parseQuotaCooldownMinutes } from "./PresetsSettingsPanel.logic";
import { SettingResetButton, SettingsRow, SettingsSection } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

export function QuotaFallbackChainSection({
  environmentId,
  settings,
  providers,
  instanceEntries,
  enabledInstanceIds,
  defaultCandidate,
  canWrite,
  onUpdate,
}: {
  readonly environmentId: EnvironmentId;
  readonly settings: UnifiedSettings;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly instanceEntries: ReadonlyArray<ProviderInstanceEntry>;
  readonly enabledInstanceIds: ReadonlySet<string>;
  readonly defaultCandidate: ModelSelection | null;
  readonly canWrite: boolean;
  readonly onUpdate: (patch: ServerSettingsPatch) => void;
}) {
  const setting = useSearchableSetting();
  const gt = useGT();
  const savedMinutes = settings.quotaCooldownMinutes ?? DEFAULT_QUOTA_COOLDOWN_MINUTES;
  const [draftState, setDraftState] = useState<{
    readonly saved: number;
    readonly raw: string;
  } | null>(null);
  const rawMinutes = draftState?.saved === savedMinutes ? draftState.raw : String(savedMinutes);
  const parsedMinutes = parseQuotaCooldownMinutes(rawMinutes);
  const isDirty = rawMinutes.trim() !== String(savedMinutes);

  const commitCooldown = () => {
    if (!canWrite) return;
    if (parsedMinutes === null) {
      toastManager.add({
        type: "error",
        title: gt("Invalid cooldown duration"),
        description: gt("Enter an integer between 1 and 1440 minutes."),
      });
      return;
    }
    onUpdate({ quotaCooldownMinutes: parsedMinutes });
    setDraftState(null);
  };

  return (
    <SettingsSection {...setting("quota-fallback-chain")}>
      <SettingsRow
        title={gt("Quota cooldown")}
        description={gt(
          "How long to temporarily cool down a rate-limited model before retrying it.",
        )}
        resetAction={
          canWrite && savedMinutes !== DEFAULT_QUOTA_COOLDOWN_MINUTES ? (
            <SettingResetButton
              ariaLabel={gt("Reset quota cooldown to default")}
              onClick={() => {
                onUpdate({ quotaCooldownMinutes: DEFAULT_QUOTA_COOLDOWN_MINUTES });
                setDraftState(null);
              }}
            />
          ) : null
        }
        control={
          <div className="flex items-center gap-2">
            <div className="w-24">
              <Input
                type="number"
                nativeInput
                min={1}
                max={1440}
                disabled={!canWrite}
                aria-label={gt("Quota cooldown minutes")}
                value={rawMinutes}
                onChange={(event) =>
                  setDraftState({ saved: savedMinutes, raw: event.target.value })
                }
                onKeyDown={(event) => {
                  if (isImeComposingKeyEvent(event)) return;
                  if (event.key === "Enter" && isDirty) commitCooldown();
                }}
              />
            </div>
            <span className="text-xs text-muted-foreground">
              <T>min</T>
            </span>
            {isDirty ? (
              <Button
                type="button"
                size="xs"
                disabled={!canWrite || parsedMinutes === null}
                onClick={commitCooldown}
              >
                <T>Save</T>
              </Button>
            ) : null}
          </div>
        }
      />
      <div className="space-y-2 border-t px-4 py-3.5">
        <div className="space-y-0.5">
          <div className="text-sm font-medium text-foreground">
            <T>Global fallback chain</T>
          </div>
          <p className="text-xs text-muted-foreground">
            <T>
              Ordered standby models tried automatically when a turn hits a quota or rate limit and
              the preset has no override chain.
            </T>
          </p>
        </div>
        <ModelChainEditor
          environmentId={environmentId}
          chain={settings.fallbackChain}
          instanceEntries={instanceEntries}
          enabledInstanceIds={enabledInstanceIds}
          settings={settings}
          providers={providers}
          defaultCandidate={defaultCandidate}
          disabled={!canWrite}
          emptyText={gt("No global fallback models configured.")}
          onChange={(fallbackChain) => onUpdate({ fallbackChain })}
        />
      </div>
    </SettingsSection>
  );
}
