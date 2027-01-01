import * as Schema from "effect/Schema";
import { expect, it } from "vite-plus/test";

import {
  AgentPreset,
  DEFAULT_AGENT_PRESET_MAX_TOOL_CALLS,
  formatMaxToolCallsThreadTag,
  parseMaxToolCallsThreadTag,
} from "./agentPreset.ts";

const decodePreset = Schema.decodeUnknownSync(AgentPreset);

it.each([
  { limits: {}, expected: 100 },
  { limits: { maxToolCalls: 28 }, expected: 28 },
])("round-trips the effective tool call limit of $expected", ({ limits, expected }) => {
  const preset = decodePreset({
    id: "scout",
    name: "Scout",
    modelSelection: { instanceId: "codex", model: "test" },
    readOnly: true,
    ...limits,
  });
  const tag = formatMaxToolCallsThreadTag(
    preset.maxToolCalls ?? DEFAULT_AGENT_PRESET_MAX_TOOL_CALLS,
  );
  expect(tag).toBe(`coop:max-tool-calls:${expected}`);
  expect(parseMaxToolCallsThreadTag([tag])).toBe(expected);
});
