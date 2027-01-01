import * as Config from "effect/Config";
import * as Effect from "effect/Effect";
import fixture from "./directWorker.events.json" with { type: "json" };
import * as Schema from "effect/Schema";
import { it } from "@effect/vitest";
import { expect } from "vite-plus/test";
import { OrchestrationV2DomainEventJson } from "./orchestrationV2.ts";

const decodeEvents = Schema.decodeUnknownEffect(Schema.Array(OrchestrationV2DomainEventJson));

it.effect("decodes every event emitted by the external MCP direct worker", () =>
  Effect.gen(function* () {
    // The gateway integration test exports the live stream when both suites run together.
    const path = yield* Config.String("COOP_DIRECT_TEST_EVENTS").pipe(Config.withDefault(""));
    const raw: unknown = path
      ? (yield* Effect.promise(() => import(/* @vite-ignore */ path, { with: { type: "json" } })))
          .default
      : fixture;
    const events = yield* decodeEvents(raw);
    const types = new Set(events.map((event) => event.type));
    for (const type of [
      "thread.created",
      "run.created",
      "node.updated",
      "plan.updated",
      "message.updated",
      "runtime-request.updated",
      "checkpoint-scope.created",
      "checkpoint.captured",
    ] as const) {
      expect(types.has(type), type).toBe(true);
    }
    const items = events.flatMap((event) =>
      event.type === "turn-item.updated" ? [event.payload.type] : [],
    );
    expect(items).toEqual(
      expect.arrayContaining([
        "user_message",
        "todo_list",
        "assistant_message",
        "file_change",
        "command_execution",
        "approval_request",
        "checkpoint",
        "system_notice",
        "error",
      ]),
    );
    const statuses = events.flatMap((event) =>
      event.type === "run.updated" ? [event.payload.status] : [],
    );
    expect(statuses).toEqual(expect.arrayContaining(["completed", "failed"]));
    const plans = events.flatMap((event) =>
      event.type === "plan.updated" && event.payload.kind === "todo_list" ? [event.payload] : [],
    );
    const cards = events.flatMap((event) =>
      event.type === "turn-item.updated" && event.payload.type === "todo_list"
        ? [event.payload]
        : [],
    );
    expect(cards.map((c) => c.steps[0]?.subtitle)).toEqual(["Inspect files", "Checked files"]);
    expect(plans.map((p) => p.status)).toEqual(["active", "completed"]);
    expect(cards.map((c) => c.steps[0]?.status)).toEqual(["running", "completed"]);
    expect(new Set(cards.map((c) => c.id)).size).toBe(1);
    expect(cards.map((c) => c.planId)).toEqual(plans.map((p) => p.id));
    expect(cards.map((c) => c.nodeId)).toEqual(plans.map((p) => p.nodeId));
  }),
);
