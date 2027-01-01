import {
  EnvironmentAuthorizationError,
  ORCHESTRATION_V2_WS_METHODS,
  OrchestrationV2GetShellSnapshotError,
  OrchestrationV2RpcSchemas,
  OrchestrationV2ShellStreamItem,
  OrchestrationV2ThreadShell,
  RpcScopeAuthorization,
  WsRpcGroup,
} from "@coop-code/contracts";
import * as Effect from "effect/Effect";
import * as Predicate from "effect/Predicate";
import { Rpc } from "effect/rpc";
import * as Schema from "effect/Schema";
import * as SchemaParser from "effect/SchemaParser";

import { sameData } from "../state/sameData.ts";

const decodeThreadShell = SchemaParser.decodeUnknownEffect(
  Schema.toCodecJson(OrchestrationV2ThreadShell),
);

// Covers every thread that updates while an agent runs; older entries only cost a redecode.
const REMEMBERED_THREAD_SHELLS = 64;
const lastDecodedThreadShells = new Map<
  unknown,
  { readonly wire: unknown; readonly thread: OrchestrationV2ThreadShell }
>();

/**
 * The server resends unchanged thread shells, and decoding one costs tens of milliseconds on a
 * mid-range phone. A payload equal to the last one for its thread reuses that decoded value.
 */
export const ThreadShellReusingUnchanged = Schema.declareConstructor<
  OrchestrationV2ThreadShell,
  typeof OrchestrationV2ThreadShell.Encoded
>()(
  [],
  () => (wire, _ast, options) => {
    const id = Predicate.hasProperty(wire, "id") ? wire.id : undefined;
    const last = lastDecodedThreadShells.get(id);
    if (last !== undefined && sameData(last.wire, wire)) {
      lastDecodedThreadShells.delete(id);
      lastDecodedThreadShells.set(id, last);
      return Effect.succeed(last.thread);
    }
    return Effect.map(decodeThreadShell(wire, options), (thread) => {
      lastDecodedThreadShells.delete(id);
      lastDecodedThreadShells.set(id, { wire, thread });
      if (lastDecodedThreadShells.size > REMEMBERED_THREAD_SHELLS) {
        lastDecodedThreadShells.delete(lastDecodedThreadShells.keys().next().value);
      }
      return thread;
    });
  },
  // The wire value is already JSON, so the parser above receives it undecoded.
  { toCodecJson: () => undefined },
);

const ShellStreamItem = OrchestrationV2ShellStreamItem.mapMembers((members) =>
  members.map((member) =>
    "thread" in member.fields && member.fields.thread === OrchestrationV2ThreadShell
      ? Schema.Struct({ ...member.fields, thread: ThreadShellReusingUnchanged })
      : member,
  ),
);

const WsOrchestrationV2SubscribeShellClientRpc = Rpc.make(
  ORCHESTRATION_V2_WS_METHODS.subscribeShell,
  {
    payload: OrchestrationV2RpcSchemas.subscribeShell.input,
    success: ShellStreamItem,
    error: Schema.Union([OrchestrationV2GetShellSnapshotError, EnvironmentAuthorizationError]),
    stream: true,
  },
);

/** `WsRpcGroup` as the client decodes it: shell stream thread updates reuse unchanged decodes. */
export const WsRpcClientGroup = WsRpcGroup.omit(ORCHESTRATION_V2_WS_METHODS.subscribeShell)
  .add(WsOrchestrationV2SubscribeShellClientRpc)
  .middleware(RpcScopeAuthorization);
