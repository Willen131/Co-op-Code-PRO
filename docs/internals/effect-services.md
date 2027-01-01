# Effect services & service boundaries

> This page includes details of the earlier implementation. For v0.2.0, see the
> [shared client services](../../packages/shared/src).

Co-op Code PRO splits runtime ownership cleanly between two layers (see
[`CODEBASE_MAP.md`](../../CODEBASE_MAP.md)):

- **Backend server (`core/crates/*`, `core/bins/coop-server`)**: Implemented in the 5-layer Rust
  workspace (`L0`–`L4`). Thin transport handlers in
  [`coop-server-gateway`](../../core/crates/coop-server-gateway/src/ws_rpc.rs) (WebSocket RPC,
  [`http_routes.rs`](../../core/crates/coop-server-gateway/src/http_routes.rs),
  [`mcp_tools.rs`](../../core/crates/coop-server-gateway/src/mcp_tools.rs), and
  [`rpc_permissions.rs`](../../core/crates/coop-server-gateway/src/rpc_permissions.rs)) decode
  inputs, enforce scopes, and delegate to `core/crates/coop-server-runtime` and `L1`/`L2` domain
  crates.
- **TypeScript Effect services (`packages/client-runtime/`, `packages/shared/`, `packages/contracts/`,
  `apps/web/`, `scripts/`)**: Client runtime orchestration, connection/auth/relay services, shared
  utilities, and tooling are written as Effect services following the rules below. The
  [Effect Service Conventions](../../.macroscope/check-run-agents/effect-service-conventions.md)
  review check enforces the same TypeScript rules; keep the two in step.

## Where a feature lives

A capability belongs on the service or crate that owns its domain (`core/crates/coop-*` for server
features; `authorization/`, `connection/`, `platform/`, `relay/`, `state/` under
`packages/client-runtime/src/` or `packages/shared/src/` for TypeScript client features). Extend
the service that already owns the domain; add a new one only when none does.

A transport handler does three things: decode the request, call one service method, and map the
service's typed errors to the transport's error. Nothing else. Filesystem, Git, process, or
persistence work, folder naming, multi-step dispatch, retries, and rollback belong in the domain
service or crate.

The reason is reach. Users trigger a capability from the WebSocket, agents reach it through MCP
tools, and scheduled tasks and the CLI run it too. Logic written into one handler is missing from
the others, and testing it needs a socket. Plain functions for pure work (a slug, an SVG, a
message) are fine next to the service; the capability itself is the service method.

In Rust `coop-server-gateway`, scope enforcement is centralized in
[`rpc_permissions.rs`](../../core/crates/coop-server-gateway/src/rpc_permissions.rs) alongside
`CLIENT_GUARDED_RPC_SCOPES` in `packages/contracts`. In TypeScript Effect services, attach per-call
tracing context with `Effect.annotateCurrentSpan` rather than creating duplicate outer spans.

## Shape of a service module

One module per TypeScript Effect service, in this order: imports, errors and schemas, the
`Context.Service` tag with its interface inline, `make`, then `layer`.
[`ConnectionResolver`](../../packages/client-runtime/src/connection/resolver.ts) and
`managedPolicyFile.ts` are good references.

```ts
export class FooWriteError extends Schema.TaggedError<FooWriteError>()("FooWriteError", {
  path: Schema.String,
  cause: Schema.Defect(),
}) {
  override get message(): string {
    return "Failed to write the foo file.";
  }
}

export class Foo extends Context.Service<
  Foo,
  { readonly write: (input: { readonly path: string }) => Effect.Effect<void, FooWriteError> }
>()("coop-code/area/Foo") {}

const make = Effect.gen(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  // ...
  return Foo.of({ write });
});

export const layer = Layer.effect(Foo, make);
```

- **Imports.** Import Effect modules as namespaces from their subpaths:
  `import * as Effect from "effect/Effect"`, never `import { Effect } from "effect"`. Consumers use
  a service module the same way: `import * as Foo from "./Foo.ts"`, then `yield* Foo.Foo` and
  `Foo.layer`. Never `import { layer as fooLayer }`. Named imports are fine for packages like
  `@coop-code/contracts` and for modules used only for a pure helper, error, schema, config value, or
  type. A barrel exposes a whole service module as `export * as TokenStore from "./tokenStore.ts"`,
  not as renamed `make` and `layer` exports.
- **Interface.** No standalone `FooShape`; name the type `Foo["Service"]`.
- **Dependencies** come from the environment (`yield* FileSystem.FileSystem`), never as parameters
  to `make`, so the types of `make` and `layer` show what they need. Never hide one in a module
  global, a closure over a singleton, or a `Layer.succeed` that calls runtime-backed or imperative
  APIs. Tests may pass service instances directly. Configuration, immutable values, and deliberate
  callbacks are fine as parameters; they aren't services.
- **`make`** exists when the module owns construction and stays private unless another module
  imports it. Knip fails CI on an unused export. Don't write `make = Effect.succeed(...)` to force
  `Layer.effect`; use the constructor that fits, like `Layer.succeed` or `Layer.sync`.
- **Names.** A module named for its implementation uses plain `make` and `layer`
  ([`resolver.ts`](../../packages/client-runtime/src/connection/resolver.ts); server terminal PTYs
  live in Rust [`coop-pty/src/session.rs`](../../core/crates/coop-pty/src/session.rs)). A port
  module that also holds implementations names them, like `makeCloudflaredRelayClient` and
  `layerCloudflared`.
- **Moves.** Moving a service deletes the old files and updates every consumer, including
  orchestration, MCP, tests, and integration harnesses. No re-export shims.
- **Tests** exercise behavior through the service, with test layers only for external dependencies.
  Don't mock the logic under test.

## Effect functions and tracing

Reusable functions use `Effect.fn("Service.operation")`, not an arrow or declaration returning
`Effect.gen`. The named form creates a span; `Effect.fn(function* ...)` only captures stack
frames. Keep `Effect.gen` for inline programs and layer construction. Use
`Effect.fnUntraced(function* ...)` for inline handlers that share the enclosing operation's span.

Default to named spans for service operations and I/O. Use `Effect.fnUntraced` deliberately for
per-chunk/per-event work, tight loops, or helpers already covered by the same operation's span.
Explain the reason beside the function or a group of related functions. A loop is not by itself
an exemption: its outer operation can still have a useful span without tracing each iteration.
Move existing span names and options into `Effect.fn` instead of adding a second span for the same
operation; annotate the current span for attributes that depend on function arguments. Keep an
explicit `withSpan` inside an untraced function when an outer tracer override must cover span creation.

Pass effect combinators after the generator body. A transform that needs the function's input
receives it after the effect. Use `Effect.fn.Return<A, E, R>` when the generator needs an explicit
return type, and preserve generic parameters, laziness, scope, and interruption behavior.

## Runtime boundaries

`ManagedRuntime.make`, `runPromise`, and `runPromiseExit` belong at application and framework
boundaries: React, native callbacks, the CLI, HTTP adapters. Never in a domain service, repository,
persistence code, or service constructor. A named adapter may bridge a service into a Promise API,
but no Effect service depends on it.

Compose a shared resource once in an application-owned layer and provide its context to integration
runtimes. Don't create a managed or Atom runtime per feature to hand it out. When acquisition can
fail and callers need a fallback, keep the failure typed: an error on the operation or an explicit
optional-service layer. Don't route around the layer with an imperative runtime.

## Errors

- **Attributes.** Failures are `Schema.TaggedError` classes with structured attributes: the
  operation or stage, the resource path or entity id, a normalized category or status. The message
  is fixed or built from those attributes, never from `cause`, `cause.message`, or a stringified
  defect. No `detail` field that copies `cause.message`.
- **Cause.** An error that wraps a failure keeps the immediate underlying error as `cause`; make it
  required when every construction wraps one. Validation and domain errors with nothing underneath
  have none.
- **Safe values.** Attributes and log annotations stay bounded: no raw payloads, command arguments
  or output, signed URLs, credentials, query strings, or arbitrary defect text. The exact value
  lives only in `cause`. Expose a category, length, count, or a URL's protocol and host instead.
  `DeviceBootError.diagnostics` is a deliberate exception: authorized device users and agents
  need the device hub's launch command and failure text to diagnose host setup. It is capped at
  2,000 characters and included in the error message; other service errors keep the rule above.
- **Translation.** Construct the error where the failure happens, and map it to a transport error
  only in the transport. A translation boundary passes through domain errors already in the target
  channel and wraps only unknown or lower-level failures. Map each failure where its context is
  known; don't wrap a whole pipeline in one generic error.
- **Discriminators.** Don't encode one distinction twice, as a specific tag and a single-value
  `operation`, `reason`, `kind`, or `phase` literal. Split classes when the distinction drives
  control flow or the user-facing message; a field that only helps diagnostics stays a field. A
  message that reaches HTTP, RPC, persisted state, or the UI is behavior, and a refactor keeps it.
- **Mappers.** Don't write a helper that only does `(...args) => new SomeError({ ...args })`. Keep
  a mapper only when it normalizes, passes domain errors through, or adds context. A mapper that
  belongs to the target error is a static factory on that class.
- **Predicates** are exported directly as `export const isFoo = Schema.is(Foo)`, not a function
  wrapping a private `Schema.is`.
- **Catching.** Catch known tags with `Effect.catchTags({ ... })`, even for one tag, not `catchTag`
  or `catchIf` with a schema predicate. `Effect.catch` is for handling the whole channel; `catchIf`
  is for structural checks like a platform error code.

## Before you push

- Does any handler you touched do more than decode, call, and map errors?
- Could an agent (MCP) or a scheduled task use this capability? If not, is that deliberate?
- Did you extend the domain's existing service before adding a new one?
- Did you run `vp run knip:check` (for TS) and `cargo xtask arch` (for Rust)? A new unused TS
  export or cross-layer Rust dependency fails CI (see [`CODEBASE_MAP.md`](../../CODEBASE_MAP.md)).
- Does every directive you added that disables a lint, type-checker, or LSP diagnostic say why, in
  a `-- reason` suffix or a comment above it?
