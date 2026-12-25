import { afterEach, expect, it, vi } from "@effect/vitest";
import { withRelayClientTracing } from "@coop-code/shared/relayTracing";
import * as Effect from "effect/Effect";
import * as Tracer from "effect/Tracer";
import "./runtime";

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
});

it("starts with local tracing and defers opening the direct DPoP key store", async () => {
  vi.resetModules();
  vi.stubEnv("VITE_RELAY_OTLP_TRACES_URL", "https://telemetry.example.test/v1/traces");
  vi.stubEnv("VITE_RELAY_OTLP_TRACES_DATASET", "relay-test");
  vi.stubEnv("VITE_RELAY_OTLP_TRACES_TOKEN", "test-token");
  const fetchFn = vi.fn<typeof fetch>();
  const open = vi.fn(() => {
    throw new Error("IndexedDB opened during runtime startup");
  });
  vi.stubGlobal("fetch", fetchFn);
  vi.stubGlobal("indexedDB", { open });
  const { runtime } = await import("./runtime");
  const { setDelegate } = await import("../observability/clientTracer");
  const spans: string[] = [];

  try {
    const { ManagedRelay } = await import("@coop-code/client-runtime/relay");
    await runtime.runPromise(ManagedRelay.ManagedRelayDpopSigner);
    setDelegate(
      Tracer.make({
        span(options) {
          spans.push(options.name);
          return new Tracer.NativeSpan(options);
        },
      }),
    );
    await runtime.runPromise(
      Effect.void.pipe(Effect.withSpan("relay.work"), withRelayClientTracing),
    );
    await runtime.runPromise(Effect.void.pipe(Effect.withSpan("user.work")));
    expect(spans).toContain("user.work");
  } finally {
    setDelegate(null);
    await runtime.dispose();
  }

  expect(fetchFn).not.toHaveBeenCalled();
  expect(open).not.toHaveBeenCalled();
});
