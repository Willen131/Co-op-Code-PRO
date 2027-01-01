import * as NodeZlib from "node:zlib";
import * as Effect from "effect/Effect";
import * as Socket from "effect/socket/Socket";
import { describe, expect, it } from "@effect/vitest";
import { joinSocketFrameParts, splitSocketFrame } from "./socketFrameParts.ts";

function receive(parts: readonly [string | Uint8Array, ...(string | Uint8Array)[]]) {
  const socket = Socket.make({
    reader: Effect.succeed({ upgrade: () => Effect.void, pull: Effect.succeed(parts) }),
    writer: Effect.succeed({ write: () => Effect.void, writeAll: () => Effect.void }),
  });
  return Effect.scoped(
    Effect.flatMap(joinSocketFrameParts(socket).reader, (reader) => reader.pull),
  );
}

describe("RPC frame part compression", () => {
  it.effect("joins gzip and plain UTF-8 parts in order across frame boundaries", () =>
    Effect.gen(function* () {
      const frame = JSON.stringify({ text: "é中文🌱".repeat(5000) });
      const [first, ...rest] = splitSocketFrame(frame);
      expect(rest.length).toBe(1);
      const parts = yield* receive([
        NodeZlib.gzipSync(first),
        ...rest,
        NodeZlib.gzipSync('{"next":true}'),
      ]);
      expect(parts).toEqual(['{"_tag":"Pong"}', frame, '{"next":true}']);
    }),
  );

  it.effect("rejects corrupted, oversized or non-UTF8 gzip data", () =>
    Effect.gen(function* () {
      for (const invalid of [
        new Uint8Array([1, 2]),
        NodeZlib.gzipSync("x".repeat(48 * 1024 + 1)),
        NodeZlib.gzipSync(new Uint8Array([255])),
      ]) {
        const failure = yield* Effect.flip(receive([invalid]));
        expect(failure.reason._tag).toBe("SocketReadError");
      }
    }),
  );
});
