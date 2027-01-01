import type { AgentPreset } from "@coop-code/contracts";
import { useMessages } from "gt-react";

import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { composerPresetLabel, formatAmbiguousPresetTitle } from "./composerPresetMentionsMessages";

export interface ComposerPresetMentionsPickerProps {
  readonly presetName: string;
  readonly candidates: ReadonlyArray<AgentPreset>;
  readonly onSelect: (preset: AgentPreset) => void;
  readonly onCancel: () => void;
}

export function ComposerPresetMentionsPicker({
  presetName,
  candidates,
  onSelect,
  onCancel,
}: ComposerPresetMentionsPickerProps) {
  const m = useMessages();
  const title = formatAmbiguousPresetTitle(m, presetName);
  const cancelLabel = composerPresetLabel(m, "cancel");
  const readOnlyLabel = composerPresetLabel(m, "readOnly");

  return (
    <div
      role="region"
      aria-label={title}
      data-composer-preset-disambiguation="true"
      className="mb-2 flex flex-col gap-2 rounded-xl border border-hairline bg-subcard px-3 py-2.5"
    >
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs font-medium text-foreground">{title}</span>
        <Button type="button" variant="ghost-muted" size="xs" onClick={onCancel}>
          {cancelLabel}
        </Button>
      </div>
      <div className="flex flex-wrap items-center gap-1.5">
        {candidates.map((preset) => (
          <Button
            key={preset.id}
            type="button"
            variant="outline"
            size="compact"
            data-composer-preset-candidate={preset.id}
            onClick={() => onSelect(preset)}
          >
            <span className="font-medium text-foreground">{preset.name}</span>
            <span className="text-muted-foreground">
              {preset.modelSelection.instanceId}/{preset.modelSelection.model}
            </span>
            {preset.readOnly ? (
              <Badge variant="secondary" size="sm">
                {readOnlyLabel}
              </Badge>
            ) : null}
          </Button>
        ))}
      </div>
    </div>
  );
}
