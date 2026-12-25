import {
  EnvironmentId,
  type OrchestrationV2ShellSnapshot,
  type OrchestrationV2ThreadFamily,
  type OrchestrationV2ThreadShell,
  ThreadId,
} from "@coop-code/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as SecureRandom from "effect/crypto/SecureRandom";
import { Atom, AtomRegistry } from "effect/reactivity";

import {
  type PendingThreadTriage,
  ThreadTriageOutboxStore,
  makeThreadTriageOutboxStore,
} from "../platform/threadTriageOutboxStore.ts";
import { EnvironmentRpcUnavailableError } from "../rpc/client.ts";
import { v2ShellSnapshot, v2ThreadShell } from "./orchestrationV2TestFixtures.ts";
import type { EnvironmentShellStatus } from "./shell.ts";
import { createThreadTriageOutbox, type ThreadTriageCommandReceipt } from "./threadTriageOutbox.ts";

const envId = EnvironmentId.make("env-outbox");
const threadId = ThreadId.make("thread-outbox-1");

function makeSetup() {
  let raw: string | null = null;
  let seq = 0;
  const store = makeThreadTriageOutboxStore((next) =>
    Effect.sync(() => {
      raw = next(raw) ?? raw;
    }),
  );
  const runtime = Atom.runtime(
    Layer.mergeAll(
      Layer.succeed(ThreadTriageOutboxStore, store),
      Layer.succeed(
        SecureRandom.SecureRandom,
        SecureRandom.make((size) => {
          seq += 1;
          const bytes = new Uint8Array(size);
          bytes[0] = seq;
          return bytes;
        }),
      ),
    ),
  );
  const thread: OrchestrationV2ThreadShell = {
    ...v2ThreadShell,
    id: threadId,
    settledOverride: null,
    settledAt: null,
    snoozedUntil: null,
  };
  const sourceAtom = Atom.make<OrchestrationV2ShellSnapshot | null>({
    ...v2ShellSnapshot,
    snapshotSequence: 5,
    threads: [thread],
  });
  const statusAtom = Atom.make<EnvironmentShellStatus>("cached");
  const sent: Array<PendingThreadTriage> = [];
  const sentDeferred = Deferred.makeUnsafe<PendingThreadTriage>();
  const outbox = createThreadTriageOutbox({
    runtime,
    sourceSnapshotAtom: () => sourceAtom,
    shellStatusAtom: () => statusAtom,
    apply: (row, action, queuedAt) =>
      action.type === "settle"
        ? row.settledOverride === "settled"
          ? row
          : { ...row, settledOverride: "settled", settledAt: queuedAt }
        : { ...row, snoozedUntil: DateTime.makeUnsafe(action.snoozedUntil) },
    send: (_registry, entry) =>
      Effect.sync(() => {
        sent.push(entry);
        Deferred.doneUnsafe(sentDeferred, Exit.succeed(entry));
      }),
    readFamily: {
      label: "readFamily",
      run: () =>
        Effect.succeed<OrchestrationV2ThreadFamily>({
          snapshotSequence: 5,
          threads: [],
        }),
    },
  });
  return {
    registry: AtomRegistry.make(),
    sourceAtom,
    statusAtom,
    outbox,
    sent,
    sentDeferred,
    thread,
  };
}

describe("createThreadTriageOutbox", () => {
  it.effect(
    "queues settle offline, overlays optimistically, blocks snooze over settle, and replays on live",
    () =>
      Effect.gen(function* () {
        const { registry, statusAtom, outbox, sent, sentDeferred } = makeSetup();
        const unmount = registry.mount(outbox.snapshotAtom(envId));
        yield* Effect.addFinalizer(() =>
          Effect.sync(() => {
            unmount();
            registry.dispose();
          }),
        );
        const offline = new EnvironmentRpcUnavailableError({
          environmentId: envId,
          message: "offline",
        });
        const settle = outbox.queueWhenOffline(
          {
            label: "settle",
            run: () =>
              Effect.fail(offline) as Effect.Effect<
                ThreadTriageCommandReceipt,
                EnvironmentRpcUnavailableError
              >,
          },
          () => ({ type: "settle" }),
        );
        const snooze = outbox.queueWhenOffline(
          {
            label: "snooze",
            run: () =>
              Effect.fail(offline) as Effect.Effect<
                ThreadTriageCommandReceipt,
                EnvironmentRpcUnavailableError
              >,
          },
          (input: { readonly threadId: ThreadId; readonly snoozedUntil: string }) => ({
            type: "snooze",
            snoozedUntil: input.snoozedUntil,
          }),
        );

        const receipt = yield* settle.run(registry, {
          environmentId: envId,
          input: { threadId },
        });
        expect(receipt.value.sequence).toBe(5);
        expect(registry.get(outbox.pendingSyncAtom(envId)).has(threadId)).toBe(true);
        expect(registry.get(outbox.snapshotAtom(envId))?.threads[0]?.settledOverride).toBe(
          "settled",
        );

        // A snooze cannot replace a queued settle.
        const snoozeExit = yield* Effect.exit(
          snooze.run(registry, {
            environmentId: envId,
            input: { threadId, snoozedUntil: "2026-06-01T00:00:00.000Z" },
          }),
        );
        expect(Exit.isFailure(snoozeExit)).toBe(true);

        // Reconnect -> live replays the queued settle and clears pendingSync.
        registry.set(statusAtom, "live");
        const replayedEntry = yield* Deferred.await(sentDeferred);
        expect(replayedEntry.action).toEqual({ type: "settle" });
        expect(sent).toHaveLength(1);
        yield* Effect.promise(() => Promise.resolve());
        yield* Effect.promise(() => Promise.resolve());
        expect(registry.get(outbox.pendingSyncAtom(envId)).size).toBe(0);
      }),
  );

  it.effect(
    "cancels a queued offline change locally via cancelQueued without calling the server",
    () =>
      Effect.gen(function* () {
        const { registry, outbox } = makeSetup();
        const unmount = registry.mount(outbox.snapshotAtom(envId));
        yield* Effect.addFinalizer(() =>
          Effect.sync(() => {
            unmount();
            registry.dispose();
          }),
        );
        const offline = new EnvironmentRpcUnavailableError({
          environmentId: envId,
          message: "offline",
        });
        const settle = outbox.queueWhenOffline(
          {
            label: "settle",
            run: () =>
              Effect.fail(offline) as Effect.Effect<
                ThreadTriageCommandReceipt,
                EnvironmentRpcUnavailableError
              >,
          },
          () => ({ type: "settle" }),
        );
        let serverCancelCalls = 0;
        const unsettle = outbox.cancelQueued(
          {
            label: "unsettle",
            run: () =>
              Effect.sync(() => {
                serverCancelCalls += 1;
                return { sequence: 6 };
              }),
          },
          "settle",
        );

        yield* settle.run(registry, { environmentId: envId, input: { threadId } });
        expect(registry.get(outbox.pendingSyncAtom(envId)).has(threadId)).toBe(true);

        const result = yield* unsettle.run(registry, {
          environmentId: envId,
          input: { threadId },
        });
        expect(result).toEqual({ sequence: 0, cancelledOnDevice: true });
        expect(serverCancelCalls).toBe(0);
        expect(registry.get(outbox.pendingSyncAtom(envId)).size).toBe(0);
      }),
  );
});
