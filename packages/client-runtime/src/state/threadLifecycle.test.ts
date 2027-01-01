import {
  EnvironmentId,
  type OrchestrationV2ShellSnapshot,
  type ThreadId,
} from "@coop-code/contracts";
import { expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import { Atom, AtomRegistry } from "effect/reactivity";
import { createOptimisticThreadLifecycle } from "./threadLifecycle.ts";
import { v2ShellSnapshot, v2ThreadId } from "./orchestrationV2TestFixtures.ts";

it.effect(
  "drops a confirmed optimistic update when the server rewinds below its starting cursor",
  () =>
    Effect.gen(function* () {
      const registry = AtomRegistry.make();
      yield* Effect.addFinalizer(() => Effect.sync(() => registry.dispose()));
      const environmentId = EnvironmentId.make("rewind");
      const source = Atom.make<OrchestrationV2ShellSnapshot>({
        ...v2ShellSnapshot,
        snapshotSequence: 20,
      }).pipe(Atom.keepAlive);
      const lifecycle = createOptimisticThreadLifecycle(() => source);
      const command = lifecycle.wrap<{ threadId: ThreadId }, never>(
        {
          label: "retitle",
          run: () => Effect.succeed({ sequence: 30 }),
        },
        (thread) => ({ ...thread, title: "optimistic" }),
      );
      yield* command.run(registry, { environmentId, input: { threadId: v2ThreadId } });
      const pending = lifecycle.pendingThreadIdsAtom(environmentId);
      expect(registry.get(pending).has(v2ThreadId)).toBe(true);
      registry.set(source, { ...v2ShellSnapshot, snapshotSequence: 25 });
      expect(registry.get(lifecycle.snapshotAtom(environmentId))?.threads[0]?.title).toBe(
        "optimistic",
      );
      registry.set(source, { ...v2ShellSnapshot, snapshotSequence: 3 });
      expect(registry.get(pending).size).toBe(0);
      expect(registry.get(lifecycle.snapshotAtom(environmentId))?.threads).toEqual(
        v2ShellSnapshot.threads,
      );
    }),
);
