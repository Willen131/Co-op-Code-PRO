import { useAtomValue } from "@effect/atom-react";
import { createProjectMemoriesEnvironmentAtoms } from "@coop-code/client-runtime/state/projectMemories";
import type { AgentPreset, EnvironmentId, MemoryScope, ProjectId } from "@coop-code/contracts";
import { Atom } from "effect/reactivity";

import { connectionAtomRuntime } from "../connection/runtime";
import { environmentPresentations } from "./presentation";
import { useEnvironmentQuery } from "./query";
import { useAtomCommand } from "./use-atom-command";

export const projectMemoriesEnvironment =
  createProjectMemoriesEnvironmentAtoms(connectionAtomRuntime);

const emptyPresetsAtom = Atom.make<ReadonlyArray<AgentPreset>>([]).pipe(
  Atom.withLabel("agent-presets:none"),
);

const environmentAgentPresetsAtom = Atom.family((environmentId: EnvironmentId) =>
  Atom.make(
    (get): ReadonlyArray<AgentPreset> =>
      get(environmentPresentations.serverConfigsAtom).get(environmentId)?.settings.agentPresets ??
      [],
  ).pipe(Atom.withLabel(`agent-presets:${environmentId}`)),
);

export function useEnvironmentAgentPresets(
  environmentId: EnvironmentId | null,
): ReadonlyArray<AgentPreset> {
  return useAtomValue(
    environmentId === null ? emptyPresetsAtom : environmentAgentPresetsAtom(environmentId),
  );
}

export function useProjectMemory(
  environmentId: EnvironmentId | null,
  target: MemoryScope | ProjectId | null,
) {
  const scope: MemoryScope | null =
    target === null
      ? null
      : typeof target === "string"
        ? { kind: "project", projectId: target }
        : target;
  return useEnvironmentQuery(
    environmentId !== null && scope !== null
      ? projectMemoriesEnvironment.get({ environmentId, input: { scope } })
      : null,
  );
}

export function useSaveProjectMemory() {
  return useAtomCommand(projectMemoriesEnvironment.save);
}

export function usePromoteProjectMemoryToGlobal() {
  return useAtomCommand(projectMemoriesEnvironment.promoteToGlobal);
}

export function useExtractProjectMemory() {
  return useAtomCommand(projectMemoriesEnvironment.extractFromThread);
}
