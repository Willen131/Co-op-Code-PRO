import { resolvePendingModelSwitch } from "@coop-code/client-runtime/handoff";
import {
  MessageId,
  ProviderDriverKind,
  ProviderInstanceId,
  RunId,
  ThreadId,
  TurnItemId,
  type ModelSelection,
  type OrchestrationV2Run,
  type OrchestrationV2TurnItem,
  type ServerProvider,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { decodeOptions } from "gt-react";
import { isValidElement } from "react";
import { describe, expect, it } from "vite-plus/test";

import type { MessageResolver } from "../../i18n/messages";
import {
  resolveEffectiveHandoffSelection,
  resolvePendingHandoff,
  type PendingHandoffProjection,
} from "../../lib/handoff";
import { pendingModelSwitchBannerItem } from "./ComposerBannerModelSwitch";
import type { ComposerBannerStackItem } from "./ComposerBannerStack";
import { formatModelSwitch } from "./modelSwitch";

const THREAD_ID = ThreadId.make("thread-model-switch");
const AT = DateTime.makeUnsafe("2026-03-17T19:12:28.000Z");
const CLAUDE = ProviderInstanceId.make("claudeAgent");
const CODEX = ProviderInstanceId.make("codex");

const PROVIDERS = [
  {
    instanceId: CLAUDE,
    driver: ProviderDriverKind.make("claudeAgent"),
    models: [
      {
        slug: "claude-opus-4-6",
        name: "Claude Opus 4.6",
        capabilities: {
          optionDescriptors: [
            {
              id: "reasoningEffort",
              type: "select",
              role: "reasoning",
              options: [
                { id: "medium", label: "Medium", isDefault: true },
                { id: "high", label: "High" },
              ],
            },
          ],
        },
      },
      {
        slug: "claude-sonnet-4-6",
        name: "Claude Sonnet 4.6",
        capabilities: {
          optionDescriptors: [
            {
              id: "reasoningEffort",
              type: "select",
              role: "reasoning",
              options: [
                { id: "medium", label: "Medium", isDefault: true },
                { id: "high", label: "High" },
              ],
            },
          ],
        },
      },
    ],
  },
  {
    instanceId: CODEX,
    driver: ProviderDriverKind.make("codex"),
    models: [{ slug: "gpt-5.4", name: "GPT-5.4" }],
  },
] as unknown as ReadonlyArray<ServerProvider>;

function descriptionText(description: ComposerBannerStackItem["description"]): string | null {
  if (typeof description === "string") return description;
  if (isValidElement<{ readonly children?: string }>(description)) {
    return description.props.children ?? null;
  }
  return null;
}

function makeRun(
  id: string,
  ordinal: number,
  modelSelection: ModelSelection,
  overrides: Partial<OrchestrationV2Run> = {},
): OrchestrationV2Run {
  return {
    id: RunId.make(id),
    threadId: THREAD_ID,
    ordinal,
    providerInstanceId: modelSelection.instanceId,
    modelSelection,
    providerThreadId: null,
    userMessageId: MessageId.make(`msg-${id}`),
    rootNodeId: null,
    activeAttemptId: null,
    status: "completed",
    requestedAt: AT,
    startedAt: AT,
    completedAt: AT,
    checkpointId: null,
    contextHandoffId: null,
    ...overrides,
  };
}

function makeUserItem(
  runId: string,
  ordinal: number,
): Extract<OrchestrationV2TurnItem, { type: "user_message" }> {
  return {
    id: TurnItemId.make(`item-${runId}-${ordinal}`),
    threadId: THREAD_ID,
    runId: RunId.make(runId),
    nodeId: null,
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal,
    status: "completed",
    title: null,
    startedAt: AT,
    completedAt: AT,
    updatedAt: AT,
    type: "user_message",
    messageId: MessageId.make(`msg-${runId}`),
    text: "prompt",
    attachments: [],
    inputIntent: "turn_start",
    createdBy: "user",
    creationSource: "web",
  };
}

const zhResolver = ((message: string) => {
  const decoded = decodeOptions(message);
  const source = typeof decoded?.$_source === "string" ? decoded.$_source : message;
  const catalog: Readonly<Record<string, string>> = {
    "Next turn": "下一轮",
    Model: "模型",
    "Reasoning effort": "推理强度",
  };
  return catalog[source] ?? source;
}) as MessageResolver;

describe("pendingModelSwitchBannerItem", () => {
  const opus: ModelSelection = { instanceId: CLAUDE, model: "claude-opus-4-6" };
  const opusHigh: ModelSelection = {
    instanceId: CLAUDE,
    model: "claude-opus-4-6",
    options: [{ id: "reasoningEffort", value: "high" }],
  };
  const sonnet: ModelSelection = { instanceId: CLAUDE, model: "claude-sonnet-4-6" };
  const codexSelection: ModelSelection = { instanceId: CODEX, model: "gpt-5.4" };

  it("shares transition copy with post-send rows and reuses i18n keys", () => {
    const modelSwitch = { from: opus, to: sonnet };
    const banner = pendingModelSwitchBannerItem({ modelSwitch, providers: PROVIDERS });
    expect(banner?.id).toBe("pending-model-switch");
    expect(banner?.variant).toBe("info");
    expect(banner?.title).toBe("Next turn · Model");
    expect(descriptionText(banner?.description)).toBe(
      formatModelSwitch(modelSwitch, PROVIDERS)?.transition,
    );

    const effortSwitch = { from: opus, to: opusHigh };
    const effortBanner = pendingModelSwitchBannerItem(
      { modelSwitch: effortSwitch, providers: PROVIDERS },
      zhResolver,
    );
    expect(effortBanner?.title).toBe("下一轮 · 推理强度");
    expect(descriptionText(effortBanner?.description)).toBe("Medium → High");

    expect(
      pendingModelSwitchBannerItem({ modelSwitch: { from: opus, to: opus }, providers: PROVIDERS }),
    ).toBeNull();
  });

  it("previews a picker switch only after output in the current context", () => {
    const item = makeUserItem("r1", 1);
    const projection: PendingHandoffProjection = {
      runs: [makeRun("r1", 1, opus)],
      visibleTurnItems: [
        {
          position: 0,
          visibility: "local",
          sourceThreadId: THREAD_ID,
          sourceItemId: item.id,
          item,
        },
      ],
    };
    expect(resolvePendingModelSwitch(projection, sonnet, PROVIDERS)).toBeNull();
    expect(resolvePendingHandoff(projection, codexSelection, PROVIDERS)).toBeNull();
    const answered = {
      ...projection,
      turnItems: [
        {
          ...item,
          id: TurnItemId.make("assistant-r1"),
          ordinal: 2,
          type: "assistant_message" as const,
          messageId: MessageId.make("reply-r1"),
          text: "answer",
          streaming: false,
        },
      ],
    };
    const entries = [
      { instanceId: CLAUDE, enabled: true, isAvailable: true },
      { instanceId: CODEX, enabled: true, isAvailable: true },
    ];

    const selected = (composerSelectedModelSelection: ModelSelection) =>
      resolveEffectiveHandoffSelection({
        composerSelectedModelSelection,
        composerModelSelectionApplies: true,
        threadModelSelection: opus,
        providerInstanceEntries: entries,
      });
    expect(resolvePendingModelSwitch(answered, selected(opus), PROVIDERS)).toBeNull();
    const pending = resolvePendingModelSwitch(answered, selected(sonnet), PROVIDERS);
    expect(pending?.modelSwitch).toEqual({ from: opus, to: sonnet });
    const banner = pending && pendingModelSwitchBannerItem({ ...pending, providers: PROVIDERS });
    expect(banner?.title).toBe("Next turn · Model");
    expect(descriptionText(banner?.description)).toBe("Opus 4.6 → Sonnet 4.6");
    expect(resolvePendingHandoff(answered, selected(sonnet), PROVIDERS)).toBeNull();

    expect(resolvePendingModelSwitch(answered, selected(codexSelection), PROVIDERS)).toBeNull();
    expect(resolvePendingHandoff(answered, selected(codexSelection), PROVIDERS)?.to).toEqual(
      codexSelection,
    );
    expect(
      resolvePendingModelSwitch(answered, selected(sonnet), PROVIDERS, { freshContext: true }),
    ).toBeNull();
  });
});
