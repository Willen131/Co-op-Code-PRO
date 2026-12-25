import { resolveMemoryScope, WS_METHODS, type MemoryScope } from "@coop-code/contracts";
import * as Effect from "effect/Effect";
import { Atom } from "effect/reactivity";

import type { EnvironmentRegistry } from "../connection/registry.ts";
import { createEnvironmentRpcCommand, createEnvironmentRpcQueryAtomFamily } from "./runtime.ts";

function memoryScopeKey(scope: MemoryScope | undefined): string {
  if (!scope) return "unknown";
  return scope.kind === "global" ? "global" : `project:${scope.projectId}`;
}

export function createProjectMemoriesEnvironmentAtoms<R, E>(
  runtime: Atom.AtomRuntime<EnvironmentRegistry | R, E>,
) {
  const rawGet = createEnvironmentRpcQueryAtomFamily(runtime, {
    label: "environment-data:project-memories:get",
    tag: WS_METHODS.projectMemoriesGet,
    staleTimeMs: 5_000,
  });

  const get: typeof rawGet = (target, mountScope) => {
    const scope = resolveMemoryScope(target.input);
    return rawGet(
      scope ? { environmentId: target.environmentId, input: { scope } } : target,
      mountScope,
    );
  };

  const save = createEnvironmentRpcCommand(runtime, {
    label: "environment-data:project-memories:save",
    tag: WS_METHODS.projectMemoriesSave,
    concurrency: {
      mode: "serial",
      key: ({ environmentId, input }) =>
        JSON.stringify([environmentId, memoryScopeKey(resolveMemoryScope(input))]),
    },
    onSuccess: ({ environmentId, input }, registry) =>
      Effect.sync(() => {
        const scope = resolveMemoryScope(input);
        if (!scope) return;
        registry.refresh(get({ environmentId, input: { scope } }));
        if (scope.kind === "project") {
          registry.refresh(get({ environmentId, input: { projectId: scope.projectId } }));
        }
      }),
  });

  const promoteToGlobal = createEnvironmentRpcCommand(runtime, {
    label: "environment-data:project-memories:promote-to-global",
    tag: WS_METHODS.projectMemoriesPromoteToGlobal,
    concurrency: {
      mode: "serial",
      key: ({ environmentId }) => JSON.stringify([environmentId, "global"]),
    },
    onSuccess: ({ environmentId }, registry) =>
      Effect.sync(() =>
        registry.refresh(get({ environmentId, input: { scope: { kind: "global" } } })),
      ),
  });

  const extractFromThread = createEnvironmentRpcCommand(runtime, {
    label: "environment-data:project-memories:extract-from-thread",
    tag: WS_METHODS.projectMemoriesExtractFromThread,
    concurrency: {
      mode: "singleFlight",
      key: ({ environmentId, input }) =>
        JSON.stringify([environmentId, input.projectId, input.threadId]),
    },
  });

  return {
    get,
    save,
    promoteToGlobal,
    extractFromThread,
  };
}
