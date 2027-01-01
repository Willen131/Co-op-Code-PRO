---
title: Effect Service Conventions
model: gpt-6-1-sol
reasoning: low
input: incremental
tools:
  - browse_code
  - modify_pr
include:
  - "apps/**/*.ts"
  - "packages/**/*.ts"
exclude:
  - "**/*.test.ts"
requires:
  - Check
maxBudgetPerRun: 5
maxBudgetPerPR: 25
conclusion: neutral
showToolCalls: true
---

# Effect service review

Review only changed TypeScript lines when a PR creates, moves, refactors, or consumes an Effect service. Do not repeat rules already enforced by `oxlint-plugin-coop` (`no-bare-effect-import`, `prefer-effect-fn`, `prefer-catch-tags`, `require-suppression-reason`, `namespace-node-imports`).

## Design judgments

- **Namespaces at service boundaries**: Import local service modules as namespaces (`WorkspacePaths.WorkspacePaths`, `WorkspacePaths.make`, `WorkspacePaths.layer`) and prefer `export * as TokenStore from "./tokenStore.ts"` in barrels. Named imports remain valid for whole packages (`@coop-code/contracts`) and pure helpers/schemas/types.
- **Canonical service module**: Order imports, errors/schemas, inline `Context.Service` tag (no standalone `FooShape`; use `Foo["Service"]`), `make` (exported only if imported elsewhere), then `layer`. When moving a service, delete old files and update consumers with no compatibility re-export shims.
- **Environment-based DI & runtime boundaries**: Acquire Effect dependencies via `yield* Foo.Foo` instead of passing service objects into factories or hiding singletons in module globals. Keep `ManagedRuntime.make`, `runPromise`, and `runPromiseExit` at framework/app boundaries (React, native callbacks, CLI), never inside domain services.
- **Structured errors**: Define service failures with `Schema.TaggedError` using bounded, safe structured attributes (no raw wire payloads, credentials, or stringified `cause.message`). Preserve the underlying error as `cause`, pass through existing domain errors at translation boundaries, and export predicates directly as `export const isFoo = Schema.is(Foo)`.
- **Tests**: For behavioral changes, require focused tests using test layers for external services only (never mocks of core logic).

## Reporting

Report only violations introduced by changed lines as concise inline comments with the expected fix. Ignore untouched legacy code. If there are no findings, reply with exactly `All clear`.
