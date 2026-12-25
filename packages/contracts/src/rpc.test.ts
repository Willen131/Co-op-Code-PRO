import { describe, expect, it } from "vite-plus/test";
import * as Exit from "effect/Exit";
import * as Schema from "effect/Schema";

import { AssetCreateUrlResult, AttachmentCreateUploadUrlResult } from "./assets.ts";
import { AuthSettingsWriteScope } from "./auth.ts";
import { CLIENT_GUARDED_RPC_SCOPES } from "./clientRpcPermissions.ts";
import { ORCHESTRATION_V2_WS_METHODS } from "./orchestrationV2.ts";
import { WS_METHODS, WsRpcGroup } from "./rpc.ts";

describe("WebSocket RPC contracts", () => {
  it("round-trips calibration resets and read-only provider skills through registered codecs", () => {
    const instanceId = "codex";
    const list = { instanceId, cwd: "/project" };
    const detail = { ...list, skillPath: "/skills/review/SKILL.md" };
    const relativePath = "references/guide.md";
    const skill = { name: "review", enabled: false, manageable: true, updatedAtMs: null };
    const cases = [
      [
        WS_METHODS.providerResetContextCalibration,
        { instanceId, modelId: "gpt" },
        { clearedCount: 0 },
      ],
      [
        WS_METHODS.providerSkillsList,
        list,
        {
          skills: [
            {
              ...skill,
              key: "review",
              path: detail.skillPath,
              scope: "user",
              canToggle: true,
              canTrash: false,
              canReveal: true,
              disabledReason: "disabled",
            },
          ],
        },
      ],
      [
        WS_METHODS.providerSkillsDetail,
        detail,
        {
          ...skill,
          agentId: instanceId,
          description: "",
          rawContent: "# Review",
          bodyMarkdown: "# Review",
          skillPath: detail.skillPath,
          skillDirPath: "/skills/review",
          bundledFiles: [relativePath],
          scopeLabel: "User",
        },
      ],
      [
        WS_METHODS.providerSkillsReadBundledFile,
        { ...detail, relativePath },
        { relativePath, content: "hello", truncated: false, byteLength: 5 },
      ],
    ] as const;
    for (const [tag, payload, result] of cases) {
      const rpc = WsRpcGroup.requests.get(tag);
      if (!rpc) throw new Error(`Missing RPC ${tag}`);
      const decodePayload = Schema.decodeSync(rpc.payloadSchema);
      const encodePayload = Schema.encodeSync(rpc.payloadSchema);
      const decodeResult = Schema.decodeSync(rpc.successSchema);
      const encodeResult = Schema.encodeSync(rpc.successSchema);
      expect(encodePayload(decodePayload(payload))).toEqual(payload);
      expect(encodeResult(decodeResult(result))).toEqual(result);
      expect(() => decodePayload({ ...payload, instanceId: "" })).toThrow();
      if (tag === WS_METHODS.providerResetContextCalibration) {
        expect(CLIENT_GUARDED_RPC_SCOPES[tag]).toBe(AuthSettingsWriteScope);
        expect(() => decodeResult({ clearedCount: -1 })).toThrow();
      } else {
        expect(Object.hasOwn(CLIENT_GUARDED_RPC_SCOPES, tag)).toBe(false);
        const error = {
          _tag: "ProviderSkillsError",
          reason: "invalid_path",
          message: "Invalid path",
        };
        const decodeError = Schema.decodeUnknownSync(rpc.errorSchema);
        const encodeError = Schema.encodeSync(rpc.errorSchema);
        expect(encodeError(decodeError(error))).toEqual(error);
      }
    }
  });

  it("only accepts asset and upload URLs on their own server routes", () => {
    const decodeAsset = Schema.decodeUnknownExit(AssetCreateUrlResult);
    const decodeUpload = Schema.decodeUnknownExit(AttachmentCreateUploadUrlResult);
    const expiresAt = 10_000;

    expect(
      Exit.isSuccess(
        decodeAsset({ relativeUrl: "/api/assets/token.sig/my%20file.png", expiresAt }),
      ),
    ).toBe(true);
    expect(
      Exit.isSuccess(
        decodeUpload({
          relativeUrl: "/api/attachments/upload/token.sig",
          expiresAt,
          attachmentId: "attachment",
        }),
      ),
    ).toBe(true);

    for (const relativeUrl of [
      "data:text/plain,hello",
      "file:///tmp/document",
      "https://other.example/document",
      "//other.example/document",
      "/api/assets/token/../../../other",
    ]) {
      expect(Exit.isFailure(decodeAsset({ relativeUrl, expiresAt }))).toBe(true);
      expect(
        Exit.isFailure(decodeUpload({ relativeUrl, expiresAt, attachmentId: "attachment" })),
      ).toBe(true);
    }
  });

  it("rejects server-internal commands sent to dispatchCommand", () => {
    const dispatchCommand = WsRpcGroup.requests.get(ORCHESTRATION_V2_WS_METHODS.dispatchCommand);
    if (dispatchCommand === undefined) throw new Error("dispatchCommand is not registered");
    const decode = Schema.decodeUnknownExit(dispatchCommand.payloadSchema);

    expect(
      Exit.isFailure(
        decode({
          type: "checkpoint.rollback.fail",
          commandId: "forged-rollback-failure",
          threadId: "thread-1",
          requestId: "rollback-1",
          message: "Forged failure.",
        }),
      ),
    ).toBe(true);
    expect(
      Exit.isSuccess(
        decode({
          type: "checkpoint.rollback",
          commandId: "rollback-1",
          threadId: "thread-1",
          scopeId: "scope-1",
          checkpointId: "checkpoint-1",
        }),
      ),
    ).toBe(true);
  });
});
