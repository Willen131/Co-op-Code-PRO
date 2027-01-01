import {
  ComposerContextId,
  ProviderInstanceId,
  type OrchestrationMessageContext,
} from "@coop-code/contracts";
import { expect, it } from "vite-plus/test";
import { fanoutMessageContext } from "./fanoutMessageContext";

it("keeps fan-out destinations independent of a one-off pick and each other's vision support", () => {
  const shared: OrchestrationMessageContext = {
    version: 1,
    records: [
      {
        version: 1,
        contextId: ComposerContextId.make("image-context"),
        label: "example",
        kind: "image",
        attachmentId: "img",
        name: "example.png",
        mimeType: "image/png",
        sizeBytes: 1024,
      },
    ],
    oneOffModelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "one-off" },
  };
  const base = { version: 1, records: shared.records };
  expect(fanoutMessageContext(shared, true, true)).toEqual(base);
  expect(fanoutMessageContext(shared, false, true)).toEqual({
    ...base,
    visionOffloadedForMain: true,
  });
  expect(fanoutMessageContext(shared, false, false)).toEqual(base);
  expect(fanoutMessageContext({ ...shared, visionOffloadedForMain: true }, true, true)).toEqual({
    ...base,
    visionOffloadedForMain: true,
  });
  expect(shared.oneOffModelSelection?.model).toBe("one-off");
});
