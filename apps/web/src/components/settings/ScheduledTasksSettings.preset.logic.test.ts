import { ProviderInstanceId, type AgentPreset } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  applySilentOrLocalCommitToggle,
  resolveScheduledTaskAccess,
  selectablePresetsForScheduledTask,
  taskToPresetDraftFields,
  validateScheduledTaskPresetBinding,
} from "./ScheduledTasksSettings.preset.logic";

const writablePreset: AgentPreset = {
  id: "builder",
  name: "Builder",
  modelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5" },
  readOnly: false,
  maxContextTokens: null,
  maxTurnsFallback: 15,
  instructions: "",
};

const readOnlyPreset: AgentPreset = {
  id: "reviewer-ro",
  name: "Read-only Reviewer",
  modelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5" },
  readOnly: true,
  maxContextTokens: 64_000,
  maxTurnsFallback: 15,
  instructions: "Check regressions only.",
};

describe("ScheduledTasksSettings.preset.logic (Patch 5)", () => {
  it("locks read-only task access without changing the original workspace choice", () => {
    const draft = {
      workspaceMode: "existing_worktree",
      runtimeMode: "auto",
      interactionMode: "default",
    } as const;
    expect(resolveScheduledTaskAccess(draft, readOnlyPreset)).toEqual({
      workspaceMode: "root",
      runtimeMode: "approval-required",
      interactionMode: "plan",
    });
    expect(resolveScheduledTaskAccess(draft, writablePreset)).toEqual(draft);
    expect(resolveScheduledTaskAccess(draft, undefined)).toEqual(draft);
    expect(draft.workspaceMode).toBe("existing_worktree");
  });

  it("applies the same access restrictions for automatically selected check presets", () => {
    const presets = [writablePreset, readOnlyPreset];
    const draft = {
      workspaceMode: "worktree",
      runtimeMode: "full-access",
      interactionMode: "default",
    } as const;
    for (const patch of [{ silentOnPass: true }, { isLocalGitCommit: true }]) {
      const fields = applySilentOrLocalCommitToggle(taskToPresetDraftFields(null), patch, presets);
      const selected = presets.find((preset) => preset.id === fields.presetId);
      expect(resolveScheduledTaskAccess(draft, selected)).toEqual({
        workspaceMode: "root",
        runtimeMode: "approval-required",
        interactionMode: "plan",
      });
    }
  });

  it("allows no preset or writable preset for standard schedules without silentOnPass", () => {
    const base = taskToPresetDraftFields(null);
    expect(validateScheduledTaskPresetBinding(base, [writablePreset, readOnlyPreset])).toEqual({
      valid: true,
      requiresReadOnlyPreset: false,
      preset: null,
      idleDelaySeconds: 60,
    });
    expect(
      validateScheduledTaskPresetBinding({ ...base, presetId: "builder" }, [
        writablePreset,
        readOnlyPreset,
      ]),
    ).toMatchObject({ valid: true, preset: writablePreset });
    expect(selectablePresetsForScheduledTask([writablePreset, readOnlyPreset], false)).toHaveLength(
      2,
    );
  });

  it("blocks save with no_readonly_presets when git.commit or silentOnPass has zero read-only presets", () => {
    const base = taskToPresetDraftFields(null);
    expect(
      validateScheduledTaskPresetBinding({ ...base, isLocalGitCommit: true }, [writablePreset]),
    ).toEqual({
      valid: false,
      requiresReadOnlyPreset: true,
      error: "no_readonly_presets",
    });
    expect(validateScheduledTaskPresetBinding({ ...base, silentOnPass: true }, [])).toEqual({
      valid: false,
      requiresReadOnlyPreset: true,
      error: "no_readonly_presets",
    });
  });

  it("rejects writable or missing presets when git.commit or silentOnPass is enabled", () => {
    const base = taskToPresetDraftFields(null);
    expect(
      validateScheduledTaskPresetBinding({ ...base, isLocalGitCommit: true, presetId: "" }, [
        writablePreset,
        readOnlyPreset,
      ]),
    ).toEqual({
      valid: false,
      requiresReadOnlyPreset: true,
      error: "readonly_preset_required",
    });
    expect(
      validateScheduledTaskPresetBinding({ ...base, silentOnPass: true, presetId: "builder" }, [
        writablePreset,
        readOnlyPreset,
      ]),
    ).toEqual({
      valid: false,
      requiresReadOnlyPreset: true,
      error: "preset_not_readonly",
    });
    expect(selectablePresetsForScheduledTask([writablePreset, readOnlyPreset], true)).toEqual([
      readOnlyPreset,
    ]);
  });

  it("accepts readOnly: true preset and validates idleDelaySeconds bounds", () => {
    const toggled = applySilentOrLocalCommitToggle(
      { ...taskToPresetDraftFields(null), presetId: "builder" },
      { isLocalGitCommit: true },
      [writablePreset, readOnlyPreset],
    );
    expect(toggled.presetId).toBe("reviewer-ro");
    expect(validateScheduledTaskPresetBinding(toggled, [writablePreset, readOnlyPreset])).toEqual({
      valid: true,
      requiresReadOnlyPreset: true,
      preset: readOnlyPreset,
      idleDelaySeconds: 60,
    });
    expect(
      validateScheduledTaskPresetBinding({ ...toggled, idleDelaySeconds: "3601" }, [
        readOnlyPreset,
      ]),
    ).toEqual({
      valid: false,
      requiresReadOnlyPreset: true,
      error: "invalid_idle_delay",
    });
  });
});
