// @effect-diagnostics nodeBuiltinImport:off - Node's recursive rm supports retries for transient Windows directory locks.
import * as NodeFSP from "node:fs/promises";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";

export const testNodeServices = Layer.effect(
  FileSystem.FileSystem,
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    return FileSystem.FileSystem.of({
      ...fs,
      makeTempDirectoryScoped: (options) =>
        Effect.acquireRelease(fs.makeTempDirectory(options), (directory) =>
          Effect.promise(() =>
            NodeFSP.rm(directory, { recursive: true, force: true, maxRetries: 3 }),
          ),
        ),
    });
  }),
).pipe(Layer.provideMerge(NodeServices.layer));
