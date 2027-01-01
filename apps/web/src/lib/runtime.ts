import * as ManagedRuntime from "effect/ManagedRuntime";
import type * as Effect from "effect/Effect";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Layer from "effect/Layer";
import * as Socket from "effect/socket/Socket";

import { layerRemoteHttpClient } from "@coop-code/client-runtime/rpc";
import { ManagedRelay } from "@coop-code/client-runtime/relay";
import { RelayWebClientId } from "@coop-code/contracts/relay";
import * as PrimaryEnvironmentHttpClient from "../environments/primary/httpClient";
import * as PrimaryEnvironmentHttpLayer from "../environments/primary/httpLayer";

import * as DirectDpopSigner from "../connection/directDpopSigner";
import * as ClientTracer from "../observability/clientTracer";

const layerHttpClient = layerRemoteHttpClient((input, init) => globalThis.fetch(input, init));
const layerManagedRelay = ManagedRelay.layer({ relayUrl: "", clientId: RelayWebClientId });
const layerSockets = Layer.succeed(Socket.WebSocketConstructor, (url, options) => {
  if (options !== undefined && typeof options !== "string" && !Array.isArray(options)) {
    throw new TypeError("Browser WebSockets require a protocol name or list");
  }
  const address = new URL(url);
  if (
    typeof DecompressionStream !== "undefined" &&
    address.searchParams.get("frameParts") === "1"
  ) {
    address.searchParams.set("gzipParts", "1");
  }
  return new WebSocket(address.href, options);
});
type RuntimeLayerSource =
  | typeof layerHttpClient
  | typeof DirectDpopSigner.layer
  | typeof SecureRandom.layerWebCrypto
  | typeof Socket.layerWebSocketConstructorGlobal
  | typeof ClientTracer.layer
  | typeof layerManagedRelay;

const primaryHttpRuntime = ManagedRuntime.make(
  PrimaryEnvironmentHttpClient.layer.pipe(Layer.provide(PrimaryEnvironmentHttpLayer.layer)),
);

export type PrimaryHttpEffectRunner = <A, E>(
  effect: Effect.Effect<A, E, PrimaryEnvironmentHttpClient.PrimaryEnvironmentHttpClient>,
) => Promise<A>;

const livePrimaryHttpRunner: PrimaryHttpEffectRunner = (effect) =>
  primaryHttpRuntime.runPromise(effect);

let primaryHttpRunner = livePrimaryHttpRunner;

export const runPrimaryHttp = <A, E>(
  effect: Effect.Effect<A, E, PrimaryEnvironmentHttpClient.PrimaryEnvironmentHttpClient>,
) => primaryHttpRunner(effect);

export function __setPrimaryHttpRunnerForTests(runner?: PrimaryHttpEffectRunner): void {
  primaryHttpRunner = runner ?? livePrimaryHttpRunner;
}

const layerRuntime = Layer.mergeAll(
  layerHttpClient,
  DirectDpopSigner.layer,
  SecureRandom.layerWebCrypto,
  layerSockets,
  ClientTracer.layer,
  layerManagedRelay,
);

export const runtime: ManagedRuntime.ManagedRuntime<
  Layer.Success<RuntimeLayerSource>,
  Layer.Error<RuntimeLayerSource>
> = ManagedRuntime.make(layerRuntime);

export const layer: Layer.Layer<
  Layer.Success<RuntimeLayerSource>,
  Layer.Error<RuntimeLayerSource>
> = Layer.effectContext(runtime.contextEffect);
