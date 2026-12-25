import {
  ORCHESTRATION_V2_WS_METHODS,
  OrchestrationV2ShellStreamItem,
  OrchestrationV2ThreadShell,
  ThreadId,
} from "@coop-code/contracts";
import * as Predicate from "effect/Predicate";
import { RpcSchema } from "effect/rpc";
import * as Schema from "effect/Schema";
import { describe, expect, it } from "vite-plus/test";

import { v2ShellSnapshot, v2ThreadShell } from "../state/orchestrationV2TestFixtures.ts";
import { WsRpcClientGroup } from "./clientGroup.ts";

const shellSuccess = WsRpcClientGroup.requests.get(
  ORCHESTRATION_V2_WS_METHODS.subscribeShell,
)!.successSchema;
if (!RpcSchema.isStreamSchema(shellSuccess)) throw new Error("subscribeShell must stream");
// The chunk decoder RpcClient derives from the rpc's stream schema.
const decodeChunk = Schema.decodeUnknownSync(
  Schema.toCodecJson(Schema.NonEmptyArray(shellSuccess.success)),
);
const threadCodec = Schema.toCodecJson(OrchestrationV2ThreadShell);
const encodeThread = Schema.encodeSync(threadCodec);
const decodeThread = Schema.decodeUnknownSync(threadCodec);

// A fresh object per call, like each socket message.
const wireThread = (thread: Partial<OrchestrationV2ThreadShell>) =>
  structuredClone(encodeThread({ ...v2ThreadShell, ...thread }));

function decodeThreadUpdated(thread: unknown) {
  const [item] = decodeChunk([{ kind: "thread.updated", sequence: 1, location: "active", thread }]);
  return Predicate.hasProperty(item, "thread") ? item.thread : undefined;
}

describe("WsRpcClientGroup shell stream", () => {
  it("reuses the decoded thread only while the payload is identical and valid", () => {
    const id = ThreadId.make("thread-remembered");
    const first = decodeThreadUpdated(wireThread({ id }));
    expect(first).toEqual(decodeThread(wireThread({ id })));
    expect(decodeThreadUpdated(wireThread({ id }))).toBe(first);

    const renamed = decodeThreadUpdated(wireThread({ id, title: "Renamed" }));
    expect(renamed).not.toBe(first);
    expect(renamed).toEqual(decodeThread(wireThread({ id, title: "Renamed" })));

    expect(() => decodeThreadUpdated({ id })).toThrow();
  });

  it("evicts the least-recently-used thread shell after 64 distinct threads", () => {
    const oldestId = ThreadId.make("thread-lru-0");
    const hotId = ThreadId.make("thread-lru-hot");
    const oldest = decodeThreadUpdated(wireThread({ id: oldestId }));
    const hot = decodeThreadUpdated(wireThread({ id: hotId }));

    // Touch hotId midway so it stays newer than oldestId, then push 64 more unique threads.
    expect(decodeThreadUpdated(wireThread({ id: hotId }))).toBe(hot);
    for (let index = 1; index <= 63; index += 1) {
      decodeThreadUpdated(wireThread({ id: ThreadId.make(`thread-lru-${index}`) }));
    }

    // oldestId was evicted (re-decoded to a fresh reference), while hotId is still cached.
    expect(decodeThreadUpdated(wireThread({ id: hotId }))).toBe(hot);
    const redecodedOldest = decodeThreadUpdated(wireThread({ id: oldestId }));
    expect(redecodedOldest).not.toBe(oldest);
    expect(redecodedOldest).toEqual(oldest);
  });

  it("decodes synchronized, snapshot-required, snapshot, and thread.removed items", () => {
    const streamItemCodec = Schema.toCodecJson(OrchestrationV2ShellStreamItem);
    const encodeStreamItem = Schema.encodeSync(streamItemCodec);
    const decodeStreamItem = Schema.decodeUnknownSync(streamItemCodec);
    const id = ThreadId.make("thread-stream-item");
    const snapshotWire = JSON.parse(
      JSON.stringify(
        encodeStreamItem({
          kind: "snapshot",
          snapshot: {
            ...v2ShellSnapshot,
            snapshotSequence: 7,
            threads: [{ ...v2ThreadShell, id }],
          },
        }),
      ),
    );
    expect(
      decodeChunk([
        { kind: "synchronized" },
        { kind: "snapshot-required" },
        snapshotWire,
        { kind: "thread.removed", sequence: 8, location: "active", threadId: id },
      ]),
    ).toEqual([
      { kind: "synchronized" },
      { kind: "snapshot-required" },
      decodeStreamItem(snapshotWire),
      { kind: "thread.removed", sequence: 8, location: "active", threadId: id },
    ]);
  });
});
