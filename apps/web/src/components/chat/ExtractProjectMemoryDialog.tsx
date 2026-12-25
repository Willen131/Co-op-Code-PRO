import {
  DEFAULT_MEMORY_MAX_BYTES,
  type EnvironmentId,
  type ProjectId,
  type ProjectMemoryExtractResult,
} from "@coop-code/contracts";
import { squashAtomCommandFailure } from "@coop-code/client-runtime/state/runtime";
import { T, useGT } from "gt-react";
import { useState } from "react";

import { useSaveProjectMemory } from "~/state/projectMemories";
import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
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
import { toastManager } from "../ui/toast";
import { Toggle, ToggleGroup } from "../ui/toggle-group";
import {
  computeDualScopeMemoryPreviews,
  createEditableMemoryCandidates,
  type CandidateTargetScope,
  type EditableMemoryCandidate,
} from "./extractProjectMemory.logic";

export interface ExtractProjectMemoryDialogProps {
  readonly open: boolean;
  readonly environmentId: EnvironmentId;
  readonly projectId: ProjectId;
  readonly extractResult: ProjectMemoryExtractResult;
  readonly onOpenChange: (open: boolean) => void;
}

export function ExtractProjectMemoryDialog(props: ExtractProjectMemoryDialogProps) {
  const gt = useGT();
  const saveMemory = useSaveProjectMemory();
  const [saving, setSaving] = useState(false);
  const [items, setItems] = useState<EditableMemoryCandidate[]>(() =>
    createEditableMemoryCandidates(props.extractResult.candidates),
  );

  const previews = computeDualScopeMemoryPreviews({
    existingProjectContent: props.extractResult.existingContent,
    existingGlobalContent: props.extractResult.globalExistingContent ?? "",
    candidates: items,
    maxBytes: props.extractResult.maxBytes || DEFAULT_MEMORY_MAX_BYTES,
  });
  const canSave = !saving && previews.totalSelectedCount > 0 && !previews.anyOverLimit;

  const handleSave = async () => {
    if (!canSave) return;
    setSaving(true);
    const writes = [
      ...(previews.project.selectedCount > 0
        ? [
            saveMemory({
              environmentId: props.environmentId,
              input: {
                scope: { kind: "project", projectId: props.projectId },
                projectId: props.projectId,
                content: previews.project.content,
              },
            }),
          ]
        : []),
      ...(previews.global.selectedCount > 0
        ? [
            saveMemory({
              environmentId: props.environmentId,
              input: {
                scope: { kind: "global" },
                content: previews.global.content,
              },
            }),
          ]
        : []),
    ];
    const results = await Promise.all(writes);
    setSaving(false);
    const failed = results.find((res) => res._tag === "Failure");
    if (!failed) {
      toastManager.add({ type: "success", title: gt("Saved lessons to memories") });
      props.onOpenChange(false);
      return;
    }
    const err = squashAtomCommandFailure(failed);
    toastManager.add({
      type: "error",
      title: gt("Could not save project memory"),
      description: err instanceof Error ? err.message : undefined,
    });
  };

  return (
    <Dialog open={props.open} onOpenChange={props.onOpenChange}>
      <DialogPopup>
        <DialogHeader>
          <DialogTitle>{gt("Extract lessons")}</DialogTitle>
          <DialogDescription>
            {gt(
              "Review candidate lessons and choose whether each saves to this project or globally.",
            )}
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          {items.length === 0 ? (
            <p className="text-sm text-muted-foreground">
              {gt("No actionable lessons were extracted from this thread.")}
            </p>
          ) : (
            <div className="space-y-2.5">
              {items.map((item) => {
                const targetScope: CandidateTargetScope = item.targetScope ?? "project";
                return (
                  <div key={item.id} className="flex items-center gap-2">
                    <Checkbox
                      checked={item.checked}
                      aria-label={gt("Include lesson")}
                      onCheckedChange={(checked) =>
                        setItems((prev) =>
                          prev.map((row) =>
                            row.id === item.id ? { ...row, checked: Boolean(checked) } : row,
                          ),
                        )
                      }
                    />
                    <div className="min-w-0 flex-1">
                      <Input
                        size="sm"
                        value={item.text}
                        onChange={(e) => {
                          const text = e.currentTarget.value;
                          setItems((prev) =>
                            prev.map((row) => (row.id === item.id ? { ...row, text } : row)),
                          );
                        }}
                      />
                    </div>
                    <div className="shrink-0">
                      <ToggleGroup
                        aria-label={gt("Target memory scope")}
                        value={[targetScope]}
                        onValueChange={(values) => {
                          const next = values[0] as CandidateTargetScope | undefined;
                          if (next !== "project" && next !== "global") return;
                          setItems((prev) =>
                            prev.map((row) =>
                              row.id === item.id ? { ...row, targetScope: next } : row,
                            ),
                          );
                        }}
                      >
                        <Toggle value="project">{gt("Current project")}</Toggle>
                        <Toggle value="global">
                          <T context="memory scope">Global</T>
                        </Toggle>
                      </ToggleGroup>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
          <div className="space-y-1 pt-1 text-xs text-muted-foreground">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span>
                {gt("Current project: {bytes} / {max} B", {
                  bytes: previews.project.byteLength,
                  max: previews.maxBytes,
                })}
              </span>
              <span>
                {gt("Global: {bytes} / {max} B", {
                  bytes: previews.global.byteLength,
                  max: previews.maxBytes,
                })}
              </span>
            </div>
            {previews.anyOverLimit ? (
              <p className="text-destructive">
                {gt("Exceeds memory capacity limit. Uncheck or shorten entries before saving.")}
              </p>
            ) : previews.anyNearLimit ? (
              <p className="text-warning-foreground">
                {gt("Near memory capacity limit. Keep entries concise.")}
              </p>
            ) : null}
          </div>
        </DialogPanel>
        <DialogFooter>
          <DialogClose render={<Button variant="outline" />}>{gt("Cancel")}</DialogClose>
          <Button disabled={!canSave} onClick={() => void handleSave()}>
            {saving ? gt("Saving...") : gt("Confirm save")}
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}
